//! Canonical source relocation is part of the existing offline installation
//! transaction. Only its private candidate authority receives path mutations.
use super::*;
use crate::skill_links::{self, PolicyTarget, SkillInstallationStatus};
use devcoordinator2_api::project::relocation;
use devcoordinator2_control::database::{Database, DatabaseConfig, DatabaseError};
use devcoordinator2_control::repository::{OfflineSourceProof, OfflineSourceRelocation};
use std::collections::BTreeMap;

mod alias;

const JOURNAL: &str = "canonical-source-handoff.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema: u8,
    pub expected_installed_manifest_sha256: String,
    pub relocation: relocation::Prepare,
    /// Explicit existing runtime roots. No home-directory discovery is implied.
    pub skill_roots: Vec<PathBuf>,
    pub policy_targets: Vec<PathBuf>,
    #[serde(default)]
    pub installer_snapshots: Vec<install::edge_source::PinnedSource>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    schema: u8,
    request: Request,
    source_commit: String,
    source_identity: String,
    receipt: relocation::Receipt,
    pointer_snapshots: Vec<SnapshotEntry>,
    policy_digest: Option<String>,
    status: String,
    #[serde(default)]
    rollback_from: Option<String>,
    #[serde(default)]
    source_proof: Option<OfflineSourceProof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original_read_alias: Option<alias::OriginalReadAlias>,
}

pub fn read_request(path: &Path, owner: u32) -> Result<Request, String> {
    serde_json::from_value(finalize::private(path, owner)?)
        .map_err(|_| "canonical source handoff request is invalid".into())
}

pub fn plan(
    manifest_path: &Path,
    request_path: &Path,
    runner: &dyn CommandRunner,
    owner: u32,
) -> Result<Value, String> {
    let manifest = install::read_and_verify_manifest_owned(manifest_path, runner, owner)?;
    let request = read_request(request_path, owner)?;
    let config = HostCutoverConfig {
        candidate_manifest: manifest_path.into(),
        source_handoff: Some(request.clone()),
        ..Default::default()
    };
    validate(&config, &manifest, &request, runner, owner)?;
    Ok(
        serde_json::json!({"schema":1,"status":"reviewable","old_source":request.relocation.old_path,"new_source":request.relocation.new_path,"source_commit":manifest.source_commit,"installed_manifest_sha256":request.expected_installed_manifest_sha256,"binary_paths":manifest.binaries.iter().map(|binary|&binary.path).collect::<Vec<_>>(),"skill_roots":request.skill_roots,"policy_targets":request.policy_targets,"installer_snapshots":request.installer_snapshots,"requires_quiescence":true,"registry_and_consumer_revalidation":"inside_the_fenced_private_candidate_authority"}),
    )
}

pub(super) fn validate(
    config: &HostCutoverConfig,
    manifest: &InstallManifest,
    request: &Request,
    runner: &dyn CommandRunner,
    owner: u32,
) -> Result<(), String> {
    if request.schema != 1
        || request.skill_roots.len() > 32
        || request.policy_targets.len() > 64
        || Path::new(&request.relocation.old_path) != Path::new(&manifest.source_root)
        || request.relocation.old_path == request.relocation.new_path
    {
        return Err(
            "canonical source handoff requires one exact supported old/new source request".into(),
        );
    }
    let old = Path::new(&request.relocation.old_path);
    let new = Path::new(&request.relocation.new_path);
    if !new.is_absolute()
        || new.components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
        || new.exists()
        || new.starts_with(old)
        || old.starts_with(new)
    {
        return Err(
            "canonical source destination must be a new, separate physical absolute path".into(),
        );
    }
    let prior = if config
        .transaction_dir
        .join("installation-snapshot.json")
        .exists()
    {
        let snapshot = read_snapshot(&config.transaction_dir, owner)?;
        let entry = snapshot
            .entries
            .iter()
            .find(|entry| Path::new(&entry.path) == config.installed_manifest)
            .ok_or("canonical source handoff has no captured installation manifest")?;
        let bytes = BASE64
            .decode(
                entry
                    .content_base64
                    .as_deref()
                    .ok_or("canonical source handoff prior manifest is not a regular file")?,
            )
            .map_err(|_| "canonical source handoff prior manifest is invalid")?;
        use sha2::Digest;
        if sha2::Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
            != request.expected_installed_manifest_sha256
        {
            return Err(
                "captured installed manifest differs from the reviewed canonical source handoff"
                    .into(),
            );
        }
        serde_json::from_slice::<InstallManifest>(&bytes)
            .map_err(|_| "captured canonical source manifest is invalid")?
    } else {
        if install::hash_file(&config.installed_manifest)?
            != request.expected_installed_manifest_sha256
        {
            return Err("installed manifest changed after canonical source handoff review".into());
        }
        install::read_and_verify_prior_manifest_owned(&config.installed_manifest, runner, owner)?
    };
    if prior.source_root != manifest.source_root
        || install::validate_live_checkout(old, false, runner)? != manifest.source_commit
    {
        return Err(
            "canonical source handoff no longer matches the clean current main installation".into(),
        );
    }
    // Executing binaries and recovery evidence must remain available when the
    // source directory moves. Their bytes and embedded commit remain verified.
    for path in manifest
        .binaries
        .iter()
        .chain(&prior.binaries)
        .map(|binary| Path::new(&binary.path))
        .chain(
            [
                &config.transaction_dir,
                &config.runtime_dir,
                &config.installed_manifest,
                &config.candidate_manifest,
                &config.postgres.config_path,
                &config.database_path,
                &config.postgres.data_dir,
                &config.postgres.socket_dir,
                &config.source_cache_dir,
                &config.instance_env,
                &config.edge_env,
                &config.edge_state_dir,
                &config.tmpfiles_path,
                &config.daemon_unit_path,
                &config.edge_unit_path,
                &config.tests_slice_unit_path,
                &config.cli_link,
                &config.tooling_link,
            ]
            .into_iter()
            .map(PathBuf::as_path),
        )
    {
        if path.starts_with(old) || path.starts_with(new) {
            return Err("move release binaries and installation evidence to their stable declared build/state roots before canonical source handoff".into());
        }
    }
    let old_dir = directory(old)?;
    let new_parent = directory(
        new.parent()
            .ok_or("canonical source destination has no parent")?,
    )?;
    let edge = install::account_by_name("devcoordinator2-edge")?;
    let traversal = runner.run(&CommandRequest {
        program: "/usr/bin/setpriv".into(),
        args: vec![
            format!("--reuid={}", edge.uid).into(),
            format!("--regid={}", edge.gid).into(),
            "--clear-groups".into(),
            "--".into(),
            "/usr/bin/test".into(),
            "-x".into(),
            new.parent().unwrap().as_os_str().to_owned(),
        ],
        environment: BTreeMap::new(),
        clear_environment: true,
    })?;
    if !traversal.success {
        return Err("the existing edge account cannot traverse the destination parent; prepare that exact source access through the reviewed installer before handoff".into());
    }
    if old_dir
        .metadata()
        .map_err(|_| "source metadata is unavailable")?
        .dev()
        != new_parent
            .metadata()
            .map_err(|_| "destination metadata is unavailable")?
            .dev()
    {
        return Err("canonical source handoff currently requires a same-filesystem rename".into());
    }
    if request
        .skill_roots
        .iter()
        .chain(&request.policy_targets)
        .any(|path| path.starts_with(old) || path.starts_with(new))
    {
        return Err("installed agent pointers must remain outside the moving source".into());
    }
    let plan = skill_links::build_skill_link_plan(old, &request.skill_roots, None)
        .map_err(|error| error.to_string())?;
    if plan.entries.iter().any(|entry| {
        !matches!(
            entry.installation.status,
            SkillInstallationStatus::DirectLink | SkillInstallationStatus::Missing
        )
    }) {
        return Err(
            "review and repair divergent agent skill installations before canonical source handoff"
                .into(),
        );
    }
    for target in &request.policy_targets {
        let source = std::fs::read_link(target)
            .map_err(|_| "canonical policy handoff requires existing direct source links")?;
        if source != old.join("reference/universal/AGENTS.md") {
            return Err(
                "canonical policy pointer differs from the reviewed installed source".into(),
            );
        }
    }
    if request.installer_snapshots.len() > 64 {
        return Err("too many reviewed installer source snapshots".into());
    }
    for source in &request.installer_snapshots {
        if source.repository != old || !source.checkout.starts_with(&config.source_cache_dir) {
            return Err(
                "installer source snapshot is outside its exact canonical cache binding".into(),
            );
        }
        install::edge_source::verify(source, runner)?;
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn directory(_: &Path) -> Result<std::fs::File, String> {
    Err("canonical source handoff requires Linux directory containment".into())
}

#[cfg(target_os = "linux")]
fn directory(path: &Path) -> Result<std::fs::File, String> {
    if !path.is_absolute() {
        return Err("source handoff paths must be absolute".into());
    }
    let root = rustix::fs::open(
        "/",
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|_| "source handoff filesystem root is unavailable")?;
    let relative = path
        .strip_prefix("/")
        .map_err(|_| "source handoff path is invalid")?;
    rustix::fs::openat2(
        &root,
        if relative.as_os_str().is_empty() {
            Path::new(".")
        } else {
            relative
        },
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
        rustix::fs::ResolveFlags::BENEATH | rustix::fs::ResolveFlags::NO_SYMLINKS,
    )
    .map(std::fs::File::from)
    .map_err(|_| {
        "canonical source handoff path traverses an unavailable or substituted directory".into()
    })
}

fn rename(source: &Path, target: &Path) -> Result<(), String> {
    let from = directory(source.parent().ok_or("source has no parent")?)?;
    let to = directory(target.parent().ok_or("target has no parent")?)?;
    rustix::fs::renameat_with(
        &from,
        source.file_name().ok_or("source has no name")?,
        &to,
        target.file_name().ok_or("target has no name")?,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(|_| "canonical source rename was refused; preserve both exact paths")?;
    from.sync_all()
        .and_then(|_| to.sync_all())
        .map_err(|_| "canonical source rename directory sync failed".into())
}

fn repair(
    path: &Path,
    principal: (u32, u32),
    root_snapshots: bool,
    runner: &dyn CommandRunner,
) -> Result<(), String> {
    let (uid, gid) = principal;
    if uid == 0 {
        return Err("canonical source Git repair requires its non-root registered owner".into());
    }
    let mut args = vec![
        "-C".into(),
        path.as_os_str().to_owned(),
        "-c".into(),
        "core.hooksPath=/dev/null".into(),
        "-c".into(),
        "core.fsmonitor=false".into(),
        "-c".into(),
        "safe.directory=*".into(),
        "worktree".into(),
        "repair".into(),
    ];
    let program = if root_snapshots {
        // The reviewed installer already creates and verifies these root-owned
        // edge snapshots with Git. Their exact prepared membership is closed.
        PathBuf::from("/usr/bin/git")
    } else {
        let mut prefix = vec![
            format!("--reuid={uid}").into(),
            format!("--regid={gid}").into(),
            "--init-groups".into(),
            "--reset-env".into(),
            "--".into(),
            "/usr/bin/git".into(),
        ];
        prefix.append(&mut args);
        args = prefix;
        PathBuf::from("/usr/bin/setpriv")
    };
    let output = runner.run(&CommandRequest {
        program,
        args,
        environment: BTreeMap::new(),
        clear_environment: true,
    })?;
    if !output.success || output.stdout_truncated || output.stderr_truncated {
        return Err(
            "canonical source linked Git repair failed; preserve its recovery transaction".into(),
        );
    }
    Ok(())
}

fn caller() -> devcoordinator2_control::access::Caller {
    devcoordinator2_control::access::Caller {
        via_edge: false,
        pid: std::process::id(),
        uid: unsafe { libc::geteuid() },
        gid: unsafe { libc::getegid() },
        client_kind: devcoordinator2_api::ClientKind::Other,
        model: None,
        effort: None,
        client_session: None,
        work: None,
        identity: None,
    }
}

fn save(transaction: &Path, journal: &Journal, owner: (u32, u32)) -> Result<(), String> {
    install::atomic_file(
        &transaction.join(JOURNAL),
        &serde_json::to_vec(journal)
            .map_err(|_| "canonical source handoff journal cannot be encoded")?,
        0o600,
        Some(owner),
    )
}

pub(super) fn apply(
    config: &HostCutoverConfig,
    manifest: &InstallManifest,
    runner: &dyn CommandRunner,
    owner: (u32, u32),
    prior_edge: Option<&install::edge_source::PinnedSource>,
) -> Result<(), String> {
    let Some(request) = &config.source_handoff else {
        return Ok(());
    };
    let mut request = request.clone();
    if let Some(source) = prior_edge
        && !request
            .installer_snapshots
            .iter()
            .any(|existing| existing.checkout == source.checkout)
    {
        request.installer_snapshots.push(source.clone());
    }
    validate(config, manifest, &request, runner, owner.0)?;
    startup_guard::require_source_stopped(
        &config.transaction_dir,
        &config.systemctl,
        runner,
        &config.daemon_unit,
        owner.0,
    )?;
    startup_guard::require_source_stopped(
        &startup_guard::edge_transaction(&config.transaction_dir),
        &config.systemctl,
        runner,
        &config.edge_unit,
        owner.0,
    )?;
    if !config
        .postgres
        .database_name
        .starts_with("devcoordinator2_candidate_")
    {
        return Err(
            "canonical source handoff requires the installer's private candidate authority".into(),
        );
    }
    let db_config = DatabaseConfig::from_file(&config.postgres.config_path)
        .map_err(|_| "private candidate authority configuration is unavailable")?
        .for_database(&config.postgres.database_name);
    let database = Database::connect_existing(&db_config)
        .map_err(|_| "private candidate authority is unavailable")?;
    let name = database
        .read(|connection| {
            connection
                .query_row("SELECT current_database()", [], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(DatabaseError::from)
        })
        .map_err(|_| "canonical source candidate identity cannot be observed")?;
    if name != config.postgres.database_name {
        return Err("canonical source handoff cannot mutate the running authority".into());
    }
    let old = Path::new(&request.relocation.old_path);
    let new = Path::new(&request.relocation.new_path);
    let mut offline = OfflineSourceRelocation::acquire(database, &config.socket_path, old)
        .map_err(|error| error.message)?;
    for source in &request.installer_snapshots {
        offline
            .include_installer_snapshot(&source.checkout)
            .map_err(|error| error.message)?;
    }
    let receipt = offline
        .prepare(request.relocation.clone(), &caller())
        .map_err(|error| error.message)?;
    let reference = relocation::Reference {
        relocation_id: receipt.relocation_id.clone(),
        expected_fingerprint: receipt.fingerprint.clone(),
    };
    let source_proof = offline
        .prepared_source_proof(&reference, &caller())
        .map_err(|error| error.message)?;
    let principal = source_proof
        .execution_principal()
        .map_err(|error| error.message)?;
    let mut targets = request.policy_targets.clone();
    let plan = skill_links::build_skill_link_plan(old, &request.skill_roots, None)
        .map_err(|error| error.to_string())?;
    targets.extend(plan.entries.iter().map(|entry| entry.destination.clone()));
    targets.sort();
    targets.dedup();
    let mut journal = Journal {
        schema: 1,
        request: request.clone(),
        source_commit: manifest.source_commit.clone(),
        source_identity: OfflineSourceRelocation::physical_identity(old)
            .map_err(|error| error.message)?,
        receipt: receipt.clone(),
        pointer_snapshots: targets
            .iter()
            .map(|target| capture_entry(target))
            .collect::<Result<Vec<_>, _>>()?,
        policy_digest: None,
        status: "prepared".into(),
        rollback_from: None,
        source_proof: Some(source_proof),
        original_read_alias: if request.relocation.retained_cwd_reader.is_some()
            || !request.relocation.additional_cwd_readers.is_empty()
        {
            Some(alias::OriginalReadAlias::create(
                &config.transaction_dir,
                new,
                principal,
            )?)
        } else {
            None
        },
    };
    save(&config.transaction_dir, &journal, owner)?;
    if let Some(alias) = &journal.original_read_alias {
        alias.forward(&config.transaction_dir, old, new)?;
    } else {
        rename(old, new)?;
    }
    journal.status = "source_moved".into();
    save(&config.transaction_dir, &journal, owner)?;
    repair(
        new,
        principal,
        !request.installer_snapshots.is_empty(),
        runner,
    )?;
    for source in &request.installer_snapshots {
        let mut moved = source.clone();
        moved.repository = new.to_path_buf();
        install::edge_source::verify(&moved, runner)?;
    }
    if install::validate_live_checkout(new, false, runner)? != manifest.source_commit {
        return Err("moved canonical source is no longer the exact clean main candidate".into());
    }
    offline
        .verify(reference.clone(), &caller())
        .map_err(|error| error.message)?;
    offline
        .commit(reference, &caller())
        .map_err(|error| error.message)?;
    journal.status = "registry_committed".into();
    save(&config.transaction_dir, &journal, owner)?;
    // Every permitted replacement was captured as an exact old direct link.
    for expected in &journal.pointer_snapshots {
        if capture_entry(Path::new(&expected.path))? != *expected {
            return Err("agent pointer changed during canonical source handoff".into());
        }
    }
    if !request.skill_roots.is_empty() {
        skill_links::apply_skill_links(
            new,
            &request.skill_roots,
            &config.transaction_dir.join("canonical-skill-links"),
            &skill_links::SkillLinkApplyOptions {
                selected_skills: None,
                allow_noncanonical: true,
                failure_after_links: None,
            },
        )
        .map_err(|error| error.to_string())?;
    }
    if !request.policy_targets.is_empty() {
        let targets = request
            .policy_targets
            .iter()
            .map(|path| {
                if path.file_name().is_some_and(|name| name == "CLAUDE.md") {
                    PolicyTarget::claude(path)
                } else {
                    PolicyTarget::codex(path)
                }
            })
            .collect::<Vec<_>>();
        let plan = skill_links::create_policy_plan(
            new,
            &config.transaction_dir.join("canonical-policy-links"),
            &targets,
        )
        .map_err(|error| error.to_string())?;
        journal.policy_digest = Some(plan.digest.clone());
        save(&config.transaction_dir, &journal, owner)?;
        skill_links::apply_policy_transaction(
            &config.transaction_dir.join("canonical-policy-links"),
            &plan.digest,
        )
        .map_err(|error| error.to_string())?;
    }
    journal.status = "pointers_applied".into();
    save(&config.transaction_dir, &journal, owner)
}

/// Roll back only before admission. The source authority was never mutated;
/// candidate path receipts remain private diagnostic evidence.
pub(super) fn rollback(
    transaction: &Path,
    runner: &dyn CommandRunner,
    owner: (u32, u32),
) -> Result<(), String> {
    let path = transaction.join(JOURNAL);
    if !path.exists() {
        return Ok(());
    }
    let mut journal: Journal = serde_json::from_value(finalize::private(&path, owner.0)?)
        .map_err(|_| "canonical source handoff recovery journal is invalid")?;
    if journal.schema != 1 {
        return Err("canonical source handoff journal version is unsupported".into());
    }
    let snapshot = read_snapshot(transaction, owner.0)?;
    if snapshot.status == "committed" {
        return Err("canonical source has admitted writes; recover the current installation without reversing its source".into());
    }
    let already_rolled_back = journal.status == "rolled_back";
    let proof=journal.source_proof.clone().ok_or("legacy source handoff journal has no captured native proof; preserve the installation guard for reviewed recovery")?;
    let principal = proof.execution_principal().map_err(|error| error.message)?;
    journal
        .rollback_from
        .get_or_insert_with(|| journal.status.clone());
    save(transaction, &journal, owner)?;
    if !already_rolled_back && let Some(digest) = &journal.policy_digest {
        skill_links::rollback_policy_transaction(
            &transaction.join("canonical-policy-links"),
            digest,
        )
        .map_err(|error| error.to_string())?;
    }
    let skills = transaction.join("canonical-skill-links");
    if !already_rolled_back && skills.exists() {
        skill_links::rollback_skill_links(&skills, false).map_err(|error| error.to_string())?;
    }
    let old = Path::new(&journal.request.relocation.old_path);
    let new = Path::new(&journal.request.relocation.new_path);
    let matches = |path: &Path| {
        OfflineSourceRelocation::physical_identity(path)
            .ok()
            .as_deref()
            == Some(journal.source_identity.as_str())
    };
    if let Some(alias) = &journal.original_read_alias {
        alias.restore(transaction, old, new, &journal.source_identity)?;
    } else if !old.exists() && matches(new) {
        rename(new, old)?;
    } else if !matches(old) || new.exists() {
        return Err("canonical source recovery paths changed; preserve both paths and the installation guard".into());
    }
    // A previous attempt may have returned the primary before dying during
    // repair. The complete captured membership must be repaired on every retry.
    proof
        .verify_repair_targets(old)
        .map_err(|error| error.message)?;
    repair(
        old,
        principal,
        !journal.request.installer_snapshots.is_empty(),
        runner,
    )?;
    proof.verify_original(old).map_err(|error| error.message)?;
    for source in &journal.request.installer_snapshots {
        install::edge_source::verify(source, runner)?;
    }
    if install::validate_live_checkout(old, false, runner)? != journal.source_commit {
        return Err(
            "original canonical source did not recover clean main and its exact commit".into(),
        );
    }
    for expected in &journal.pointer_snapshots {
        if capture_entry(Path::new(&expected.path))? != *expected {
            return Err(
                "original agent pointer was not restored; preserve the installation guard".into(),
            );
        }
    }
    journal.status = "rolled_back".into();
    save(transaction, &journal, owner)
}

pub(super) fn destination(config: &HostCutoverConfig) -> Option<&Path> {
    config
        .source_handoff
        .as_ref()
        .map(|request| Path::new(&request.relocation.new_path))
}

pub(super) fn recovery_source(
    transaction: &Path,
    snapshot: &InstallationSnapshot,
    owner: u32,
) -> Result<Option<PathBuf>, String> {
    let path = transaction.join(JOURNAL);
    if !path.exists() {
        return Ok(None);
    }
    let journal: Journal = serde_json::from_value(finalize::private(&path, owner)?)
        .map_err(|_| "canonical source recovery journal is invalid")?;
    if journal.schema != 1 || journal.source_commit != snapshot.candidate_commit {
        return Err("canonical source recovery belongs to another installation".into());
    }
    let committed = snapshot.status == "committed";
    let path = PathBuf::from(if committed {
        &journal.request.relocation.new_path
    } else {
        &journal.request.relocation.old_path
    });
    let physical = if let Some(alias) = &journal.original_read_alias {
        alias.physical(
            Path::new(&journal.request.relocation.old_path),
            Path::new(&journal.request.relocation.new_path),
            &journal.source_identity,
        )?
    } else if path.exists() {
        path.as_path()
    } else {
        Path::new(&journal.request.relocation.new_path)
    };
    if OfflineSourceRelocation::physical_identity(physical).map_err(|error| error.message)?
        != journal.source_identity
    {
        return Err("canonical source recovery cannot prove the prepared physical checkout".into());
    }
    Ok(Some(path))
}

/// Exercise the durable filesystem recovery branch in the existing isolated
/// installer fixture. This creates a new fault state and never edits a sealed
/// transaction or any installed binding.
#[cfg(feature = "selftest-fixtures")]
pub(super) fn rehearse_interrupted_recovery(
    config: &HostCutoverConfig,
    completed: &Path,
    runner: &dyn CommandRunner,
) -> Result<(), String> {
    let root = super::rehearsal::service_root(config)?;
    startup_guard::require_stopped(&config.systemctl, runner, &config.daemon_unit)?;
    startup_guard::require_stopped(&config.systemctl, runner, &config.edge_unit)?;
    let replay = root.join("cutover/source-handoff-interruption-replay");
    if replay.exists() {
        return Err("interrupted source recovery fixture already exists".into());
    }
    install::ensure_owned_directory(&replay, 0o700, (0, 0))?;
    let mut journal: Journal =
        serde_json::from_value(finalize::private(&completed.join(JOURNAL), 0)?)
            .map_err(|_| "completed source handoff fixture journal is invalid")?;
    if journal.status != "rolled_back"
        || journal.rollback_from.as_deref() != Some("pointers_applied")
    {
        return Err("interruption replay requires a completed real source handoff rollback".into());
    }
    let old = PathBuf::from(&journal.request.relocation.old_path);
    let new = PathBuf::from(&journal.request.relocation.new_path);
    if !old.starts_with(&root) || !new.starts_with(&root) {
        return Err("source interruption fixture escapes its owned root".into());
    }
    let proof = journal
        .source_proof
        .clone()
        .ok_or("interruption fixture has no prepared native proof")?;
    let principal = proof.execution_principal().map_err(|error| error.message)?;
    journal.status = "source_moved".into();
    journal.rollback_from = None;
    journal.policy_digest = None;
    save(&replay, &journal, (0, 0))?;
    let mut snapshot = read_snapshot(completed, 0)?;
    snapshot.status = "prepared".into();
    snapshot.transaction_dir = path_text(&replay)?;
    write_snapshot(&snapshot, "prepared", (0, 0))?;
    rename(&old, &new)?;
    repair(
        &new,
        principal,
        !journal.request.installer_snapshots.is_empty(),
        runner,
    )?;
    std::fs::create_dir(&old)
        .map_err(|_| "cannot create isolated replacement-path negative control")?;
    let refused = rollback(&replay, runner, (0, 0)).is_err();
    if !refused
        || !old.is_dir()
        || OfflineSourceRelocation::physical_identity(&new).map_err(|error| error.message)?
            != journal.source_identity
    {
        return Err(
            "source recovery did not preserve a foreign replacement and its original source".into(),
        );
    }
    std::fs::remove_dir(&old)
        .map_err(|_| "isolated replacement-path control changed; preserve it")?;
    rollback(&replay, runner, (0, 0))?;
    if new.exists()
        || OfflineSourceRelocation::physical_identity(&old).map_err(|error| error.message)?
            != journal.source_identity
    {
        return Err("interrupted source recovery failed its physical identity proof".into());
    }
    let return_replay = root.join("cutover/source-handoff-return-rename-replay");
    if return_replay.exists() {
        return Err("return-rename interruption fixture already exists".into());
    }
    install::ensure_owned_directory(&return_replay, 0o700, (0, 0))?;
    journal.status = "source_moved".into();
    journal.rollback_from = None;
    save(&return_replay, &journal, (0, 0))?;
    let mut returned_snapshot = read_snapshot(completed, 0)?;
    returned_snapshot.status = "prepared".into();
    returned_snapshot.transaction_dir = path_text(&return_replay)?;
    write_snapshot(&returned_snapshot, "prepared", (0, 0))?;
    rename(&old, &new)?;
    repair(
        &new,
        principal,
        !journal.request.installer_snapshots.is_empty(),
        runner,
    )?;
    // Simulate process death after the return rename, before linked worktrees
    // or root-private pins have been repaired.
    rename(&new, &old)?;
    if proof.verify_original(&old).is_ok() {
        return Err("return-rename fault did not leave captured Git links unrepaired".into());
    }
    rollback(&return_replay, runner, (0, 0))?;
    proof.verify_original(&old).map_err(|error| error.message)?;
    let returned = finalize::private(&return_replay.join(JOURNAL), 0)?;
    if returned["status"] != "rolled_back" {
        return Err("resumed return-rename recovery did not publish a verified rollback".into());
    }
    Ok(())
}
