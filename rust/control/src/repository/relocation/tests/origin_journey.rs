//! A running immutable generation may retain a different source origin.
//! This fixture preserves real HTTP services, PostgreSQL and rollback history.
use super::*;
use crate::deployment_state::DeploymentStore;
use crate::docker::{DockerCli, DockerControl, DockerInvocation};
use crate::systemd::SystemdControl;

fn linked(world: &World, name: &str) -> RegisteredRepository {
    let path = world._temporary.path().join(name);
    git(
        &world.old,
        &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
    );
    let registered = world
        .registry
        .register(&path, world.caller.uid, world.caller.gid)
        .unwrap();
    world.database.transaction(|connection| {
        let document:String=connection.query_row("SELECT record_json FROM project_checkouts WHERE worktree_id=$1",[&world.registered.worktree_id],|row|row.get(0))?;
        let mut row:serde_json::Value=serde_json::from_str(&document).unwrap();
        row["worktree_id"]=registered.worktree_id.clone().into();row["role"]="worktree".into();row["relative_path"]=name.into();row["protection_reasons"]=serde_json::json!([]);
        connection.execute("INSERT INTO project_checkouts(project_id,worktree_id,repository_id,physical_repository_id,absolute_path,role,record_json,updated_at,updated_by) VALUES('p-relocation',$1,$2,$2,$3,'worktree',$4,'t','fixture')",(&registered.worktree_id,&registered.repository_id,path.to_string_lossy().into_owned(),row.to_string()))?;
        Ok(())
    }).unwrap();
    registered
}

fn sql(container: &str, query: &str) -> String {
    let output = DockerCli::system()
        .invoke(
            DockerInvocation::new(
                vec![
                    "exec".into(),
                    "--user".into(),
                    "postgres".into(),
                    container.into(),
                    "psql".into(),
                    "--username=origin_fixture".into(),
                    "--dbname=origin_fixture".into(),
                    "--no-align".into(),
                    "--tuples-only".into(),
                    "--command".into(),
                    query.into(),
                ],
                Duration::from_secs(20),
            )
            .unwrap(),
        )
        .unwrap();
    assert!(
        output.success() && !output.stdout_truncated,
        "the exact fixture PostgreSQL query failed"
    );
    output.stdout.trim().into()
}

fn native_processes(
    status: &devcoordinator2_api::results::DeploymentStatus,
) -> Vec<(String, Vec<(String, String)>)> {
    let systemd = crate::systemd::SystemdCli::default();
    status
        .components
        .iter()
        .filter(|component| component.r#type == "process")
        .map(|component| {
            let unit = component.binding.identity.as_ref().unwrap();
            (
                component.name.clone(),
                systemd
                    .show_unit(
                        unit,
                        &["MainPID", "ExecMainStartTimestampMonotonic", "ActiveState"],
                    )
                    .unwrap(),
            )
        })
        .collect()
}

fn refused(
    world: &World,
    request: &api::Prepare,
    result: Result<api::Receipt, ProtocolError>,
    label: &str,
) {
    if let Ok(receipt) = &result {
        let _ = world
            .registry
            .relocate_cancel(World::reference(receipt), &world.caller);
    }
    let error = result.expect_err(label);
    assert_eq!(
        error.code,
        devcoordinator2_api::ErrorCode::ConfigurationConflict,
        "{label}: {error:?}"
    );
    assert!(
        Path::new(&request.old_path).exists() && !Path::new(&request.new_path).exists(),
        "a refusal must leave both endpoints unchanged"
    );
    eprintln!("origin refusal: {label}: {}", error.message);
}

fn responses(status: &devcoordinator2_api::results::DeploymentStatus) -> Vec<serde_json::Value> {
    status
        .components
        .iter()
        .filter(|component| component.r#type == "process")
        .map(|component| {
            let port = component.port.unwrap();
            let response = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap()
                .get(format!("http://127.0.0.1:{port}/healthz"))
                .send()
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            response.json().unwrap()
        })
        .collect()
}

#[test]
#[ignore = "root native Git/PostgreSQL/Docker/systemd with reserved31050-31059; no installed service"]
fn real_running_independent_generations_keep_http_postgres_and_rollback_during_origin_moves() {
    let mut world = World::new();
    let mut configuration = super::deployment_journey::config(&world);
    configuration.port_range = (31050, 31059);
    world.registry = world.registry.with_deployment_inputs(&configuration);
    let owner = linked(&world, "original-deployment");
    let owner_path = PathBuf::from(&owner.worktree_path);
    let fixture = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .join("devcoordinator2-executor-test-fixture");
    assert!(fixture.is_file());
    let command = serde_json::to_string(&vec![
        fixture.to_str().unwrap(),
        "http-server-file",
        "version.txt",
    ])
    .unwrap();
    let mut declaration="schema=2\n[deployment.service]\nsource='checkout'\ncomponents=['db','api','frontend','worker']\n[deployment.service.component.db]\ntype='postgres'\nimage='postgres:16-alpine'\ndatabase='origin_fixture'\nuser='origin_fixture'\n".to_owned();
    for name in ["api", "frontend", "worker"] {
        declaration.push_str(&format!("[deployment.service.component.{name}]\ntype='process'\ncommand={command}\nport=true\nroute={}\nhealth={{path='/healthz',timeout_seconds=20}}\ndepends_on=['db']\n",name=="frontend"));
    }
    write_owned(owner_path.join(".devcoordinator.toml"), &declaration);
    write_owned(owner_path.join("version.txt"), "initial\n");
    git(&owner_path, &["add", ".devcoordinator.toml", "version.txt"]);
    git(&owner_path, &["commit", "-qm", "initial immutable app"]);
    let deployments = crate::deployments::Deployments::new(
        configuration.clone(),
        world.database.clone(),
        world.registry.clone(),
    );
    let store = DeploymentStore::new(world.database.clone());
    let id = DeploymentStore::deployment_id(&owner.worktree_id, "service", "checkout");
    eprintln!(
        "origin fixture identities: driver={} deployment={id}",
        std::process::id()
    );
    struct Cleanup {
        deployments: crate::deployments::Deployments,
        id: String,
        caller: Caller,
        configuration: crate::config::Config,
        registry: Registry,
        git_root: PathBuf,
        pending: std::cell::RefCell<Option<(api::Receipt, String)>>,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            if let Some((receipt, identity)) = self.pending.get_mut().take() {
                let pending = self
                    .registry
                    .database
                    .read(|connection| {
                        let stored = load_relocation(connection, &receipt.relocation_id)?;
                        Ok(matches!(
                            stored.receipt.state.as_str(),
                            "prepared" | "verified"
                        ))
                    })
                    .unwrap_or(false);
                if pending {
                    let old = Path::new(&receipt.old_path);
                    let new = Path::new(&receipt.new_path);
                    if !old.exists()
                        && directory_identity(new).ok().as_ref() == Some(&identity)
                        && std::fs::rename(new, old).is_ok()
                    {
                        git(
                            &self.git_root,
                            &["worktree", "repair", old.to_str().unwrap()],
                        );
                    }
                    let _ = self
                        .registry
                        .relocate_cancel(World::reference(&receipt), &self.caller);
                }
            }
            let _ =
                self.deployments
                    .control("stop", None, None, Some(&self.id), None, &self.caller);
            let _ = self
                .deployments
                .remove(None, None, Some(&self.id), true, &self.caller);
            let systemd = crate::systemd::SystemdCli::default();
            for slice in [
                format!(
                    "{}-{}.slice",
                    self.configuration.deploy_unit_prefix(),
                    self.id
                ),
                format!("{}.slice", self.configuration.deploy_unit_prefix()),
                self.configuration.slice_name.clone(),
            ] {
                if let Ok(group) = systemd.control_group_path(&slice)
                    && systemd.prove_cgroup_empty(group.as_deref(), Duration::ZERO)
                {
                    let _ = systemd.stop_unit(&slice);
                }
            }
        }
    }
    let _cleanup = Cleanup {
        deployments: deployments.clone(),
        id: id.clone(),
        caller: world.caller.clone(),
        configuration: configuration.clone(),
        registry: world.registry.clone(),
        git_root: world.old.clone(),
        pending: std::cell::RefCell::new(None),
    };
    deployments
        .apply(owner_path.to_str(), Some("service"), None, &world.caller)
        .unwrap();
    let mut origins = Vec::new();
    for (name, version) in [("previous-origin", "one"), ("current-origin", "two")] {
        let origin = linked(&world, name);
        let path = PathBuf::from(&origin.worktree_path);
        write_owned(path.join(".devcoordinator.toml"), &declaration);
        write_owned(path.join("version.txt"), format!("{version}\n"));
        git(&path, &["add", ".devcoordinator.toml", "version.txt"]);
        git(&path, &["commit", "-qm", "independent candidate"]);
        let candidate = devcoordinator2_api::params::DeploymentCandidateSource {
            path: path.to_string_lossy().into_owned(),
            commit: git(&path, &["rev-parse", "HEAD"]),
        };
        deployments
            .apply_with_candidate(None, None, Some(&id), Some(&candidate), &world.caller)
            .unwrap();
        origins.push(origin);
    }
    let before = store.get(&id).unwrap().unwrap();
    // The real persistent DB predates retained generation history. Reproduce
    // that existing absence without recreating the old activation receipt.
    world
        .database
        .transaction(|connection| {
            connection.execute(
                "DELETE FROM generations WHERE deployment_id=$1 AND number<$2 AND number<>$3",
                (
                    &id,
                    before.current_generation.unwrap(),
                    before.previous_generation.unwrap(),
                ),
            )?;
            Ok(())
        })
        .unwrap();
    let current = store
        .generation(&id, before.current_generation.unwrap())
        .unwrap()
        .unwrap();
    let previous = store
        .generation(&id, before.previous_generation.unwrap())
        .unwrap()
        .unwrap();
    let before_status = deployments
        .status(None, None, Some(&id), &world.caller)
        .unwrap();
    let before_http = responses(&before_status);
    let before_native = native_processes(&before_status);
    assert!(before_http.iter().all(|row| row["version"] == "two"));
    let postgres = before_status
        .components
        .iter()
        .find(|component| component.name == "db")
        .unwrap()
        .binding
        .identity
        .clone()
        .unwrap();
    sql(
        &postgres,
        "CREATE TABLE origin_payload(value text PRIMARY KEY); INSERT INTO origin_payload VALUES ('preserved user payload');",
    );
    git(
        &world.old,
        &[
            "worktree",
            "remove",
            "--force",
            owner_path.to_str().unwrap(),
        ],
    );
    assert!(!owner_path.exists());
    for origin in &origins {
        let old = PathBuf::from(&origin.worktree_path);
        let new = old.with_extension("moved");
        write_owned(
            old.join("valuable-untracked.txt"),
            "preserve unrelated local work\n",
        );
        let identity = directory_identity(&old).unwrap();
        let rows_before = store.get(&id).unwrap().unwrap();
        let components_before = store.components(&id).unwrap();
        let mut request = world.request.clone();
        request.worktree_id = origin.worktree_id.clone();
        request.old_path = old.to_string_lossy().into_owned();
        request.new_path = new.to_string_lossy().into_owned();
        request.idempotency_key = format!("independent-origin-{}", origin.worktree_id);
        if origin.worktree_path.ends_with("previous-origin") {
            std::fs::create_dir(&owner_path).unwrap();
            own(&owner_path);
            let result = world
                .registry
                .relocate_prepare(request.clone(), &world.caller);
            std::fs::remove_dir(&owner_path).unwrap();
            refused(
                &world,
                &request,
                result,
                "original missing source cannot silently become a new draft",
            );
            for retained in [&current, &previous] {
                let alternate = if retained.number == current.number {
                    previous.commit_hash.as_ref().unwrap()
                } else {
                    current.commit_hash.as_ref().unwrap()
                };
                git(&retained.path, &["update-ref", "HEAD", alternate]);
                let result = world
                    .registry
                    .relocate_prepare(request.clone(), &world.caller);
                git(
                    &retained.path,
                    &["update-ref", "HEAD", retained.commit_hash.as_ref().unwrap()],
                );
                refused(
                    &world,
                    &request,
                    result,
                    "retained current or rollback HEAD mismatch",
                );
                let configuration = retained.path.join(".devcoordinator.toml");
                let original = std::fs::read(&configuration).unwrap();
                for reference in [
                    old.to_string_lossy().into_owned(),
                    super::scoped_inputs::relative_reference(&retained.path, &old),
                ] {
                    let changed = declaration.replacen(
                        "depends_on=['db']",
                        &format!(
                            "env={{ORIGIN_INPUT={}}}\ndepends_on=['db']",
                            serde_json::to_string(&reference).unwrap()
                        ),
                        1,
                    );
                    write_owned(&configuration, changed);
                    let result = world
                        .registry
                        .relocate_prepare(request.clone(), &world.caller);
                    write_owned(&configuration, &original);
                    refused(
                        &world,
                        &request,
                        result,
                        "actual retained application input still depends on the moving source",
                    );
                }
                let saved = world._temporary.path().join("hidden-retained-config");
                std::fs::rename(&configuration, &saved).unwrap();
                let result = world
                    .registry
                    .relocate_prepare(request.clone(), &world.caller);
                std::fs::rename(saved, &configuration).unwrap();
                refused(
                    &world,
                    &request,
                    result,
                    "required current or rollback configuration is missing",
                );
            }
            let git_pointer = std::fs::read_to_string(current.path.join(".git")).unwrap();
            let administration =
                PathBuf::from(git_pointer.strip_prefix("gitdir: ").unwrap().trim_end());
            let lock = administration.join("index.lock");
            write_owned(&lock, b"");
            let result = world
                .registry
                .relocate_prepare(request.clone(), &world.caller);
            std::fs::remove_file(lock).unwrap();
            refused(
                &world,
                &request,
                result,
                "retained private Git lock remains protected",
            );
            let index = administration.join("index");
            let saved_index = world._temporary.path().join("saved-private-index");
            std::fs::rename(&index, &saved_index).unwrap();
            std::os::unix::fs::symlink(&saved_index, &index).unwrap();
            let result = world
                .registry
                .relocate_prepare(request.clone(), &world.caller);
            std::fs::remove_file(&index).unwrap();
            std::fs::rename(&saved_index, &index).unwrap();
            refused(
                &world,
                &request,
                result,
                "retained private Git index alias is unknown",
            );
            std::fs::rename(&index, &saved_index).unwrap();
            let file = std::fs::File::create(&index).unwrap();
            own(&index);
            file.set_len(64 * 1024 * 1024 + 1).unwrap();
            drop(file);
            let result = world
                .registry
                .relocate_prepare(request.clone(), &world.caller);
            std::fs::remove_file(&index).unwrap();
            std::fs::rename(&saved_index, &index).unwrap();
            refused(
                &world,
                &request,
                result,
                "retained private Git administration has a finite content budget",
            );
            let backlink = administration.join("gitdir");
            let original = std::fs::read(&backlink).unwrap();
            write_owned(&backlink, owner_path.join(".git").as_os_str().as_bytes());
            let result = world
                .registry
                .relocate_prepare(request.clone(), &world.caller);
            write_owned(&backlink, original);
            refused(
                &world,
                &request,
                result,
                "retained Git administration must point back to its own checkout",
            );
            world.database.transaction(|connection| {connection.execute("UPDATE components SET binding_identity='devcoordinator2-rustint-unknown-origin-unit.service' WHERE deployment_id=$1 AND name='api'",[&id])?;Ok(())}).unwrap();
            let result = world
                .registry
                .relocate_prepare(request.clone(), &world.caller);
            world.database.transaction(|connection| {connection.execute("UPDATE components SET binding_identity=$1 WHERE deployment_id=$2 AND name='api'",(components_before.iter().find(|component|component.name=="api").unwrap().binding_identity.as_deref(),&id))?;Ok(())}).unwrap();
            refused(
                &world,
                &request,
                result,
                "unknown process binding is never adopted",
            );
            let saved_origin = store
                .generation_origin(&id, current.number)
                .unwrap()
                .unwrap();
            world.database.transaction(|connection| {connection.execute("DELETE FROM generation_source_origins WHERE deployment_id=$1 AND number=$2",(&id,current.number))?;Ok(())}).unwrap();
            let result = world
                .registry
                .relocate_prepare(request.clone(), &world.caller);
            world.database.transaction(|connection| {connection.execute("INSERT INTO generation_source_origins(deployment_id,number,worktree_id,path) VALUES($1,$2,$3,$4)",(&id,current.number,&saved_origin.worktree_id,saved_origin.path.to_string_lossy().into_owned()))?;Ok(())}).unwrap();
            refused(
                &world,
                &request,
                result,
                "a missing selected source origin must not be fabricated",
            );
            let copied = tempfile::tempdir_in("/dev/shm").unwrap();
            own(copied.path());
            world.database.transaction(|connection| {connection.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES('p-relocation','origin-copy-root','source','Copy boundary',$1)",[copied.path().to_string_lossy().into_owned()])?;Ok(())}).unwrap();
            let mut copy = request.clone();
            copy.new_path = copied
                .path()
                .join("copied-origin")
                .to_string_lossy()
                .into_owned();
            copy.idempotency_key = "independent-origin-copy-refusal".into();
            refused(
                &world,
                &copy,
                world.registry.relocate_prepare(copy.clone(), &world.caller),
                "origin independence does not authorize cross-device retirement",
            );
            struct Reader(std::process::Child);
            impl Drop for Reader {
                fn drop(&mut self) {
                    let _ = self.0.kill();
                    let _ = self.0.wait();
                }
            }
            let payload = old.join("valuable-untracked.txt");
            let mut reader = Reader(
                Command::new("/usr/bin/setpriv")
                    .args([
                        format!("--reuid={}", world.caller.uid),
                        format!("--regid={}", world.caller.gid),
                    ])
                    .args([
                        "--init-groups",
                        "--reset-env",
                        "--",
                        "/bin/sh",
                        "-c",
                        "exec 3<\"$1\"; exec /usr/bin/sleep 60",
                        "origin-reader",
                    ])
                    .arg(&payload)
                    .current_dir(world._temporary.path())
                    .spawn()
                    .unwrap(),
            );
            let until = Instant::now() + Duration::from_secs(3);
            while std::fs::read_link(format!("/proc/{}/fd/3", reader.0.id()))
                .ok()
                .as_deref()
                != Some(payload.as_path())
            {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(10));
            }
            let result = world
                .registry
                .relocate_prepare(request.clone(), &world.caller);
            reader.0.kill().unwrap();
            reader.0.wait().unwrap();
            drop(reader);
            if let Ok(receipt) = &result {
                let _ = world
                    .registry
                    .relocate_cancel(World::reference(receipt), &world.caller);
            }
            assert_eq!(
                result.unwrap_err().code,
                devcoordinator2_api::ErrorCode::StorageBlocked,
                "an actual outside-cwd reader still blocks the source move"
            );
            assert!(old.exists() && !new.exists());
        }
        let admission = deployments
            .prepare_mutation_admission(None, None, Some(&id), &world.caller)
            .unwrap()
            .unwrap();
        assert!(matches!(
            admission,
            crate::daemon::PreparedAdmission::Ready(_)
        ));
        let queued = world
            .registry
            .relocate_prepare(request.clone(), &world.caller)
            .unwrap_err();
        assert_eq!(
            queued.code,
            devcoordinator2_api::ErrorCode::Busy,
            "an admitted foreground mutation owns its source until execution finishes"
        );
        drop(admission);
        let prepared = world
            .registry
            .relocate_prepare(request, &world.caller)
            .unwrap();
        *_cleanup.pending.borrow_mut() = Some((prepared.clone(), identity.clone()));
        assert!(prepared.pending_deployments.is_empty());
        assert!(
            deployments
                .control("restart", None, None, Some(&id), None, &world.caller)
                .is_err(),
            "pending origin metadata fences mutations while the app continues serving"
        );
        std::fs::rename(&old, &new).unwrap();
        git(&world.old, &["worktree", "repair", new.to_str().unwrap()]);
        // Unrelated sibling refs, hooks and objects are not part of the linked
        // origin move or the retained generations' private administration.
        git(
            &world.old,
            &[
                "update-ref",
                "refs/heads/unrelated-origin-proof",
                current.commit_hash.as_ref().unwrap(),
            ],
        );
        write_owned(
            world.old.join(".git/hooks/unrelated-origin-proof"),
            "unrelated retained hook bytes\n",
        );
        git(&world.old, &["hash-object", "-w", "tracked.txt"]);
        let pointer = std::fs::read_to_string(current.path.join(".git")).unwrap();
        let index =
            PathBuf::from(pointer.strip_prefix("gitdir: ").unwrap().trim_end()).join("index");
        for input in [index, current.path.join(".git")] {
            let saved = world
                ._temporary
                .path()
                .join("retained-input-before-replacement");
            std::fs::rename(&input, &saved).unwrap();
            assert!(
                Command::new("/usr/bin/cp")
                    .arg("-a")
                    .arg(&saved)
                    .arg(&input)
                    .status()
                    .unwrap()
                    .success()
            );
            let replaced = world
                .registry
                .relocate_verify(World::reference(&prepared), &world.caller);
            std::fs::remove_file(&input).unwrap();
            std::fs::rename(saved, &input).unwrap();
            assert!(
                replaced.is_err(),
                "equal input bytes cannot replace a retained generation's native identity"
            );
        }
        world
            .registry
            .relocate_verify(World::reference(&prepared), &world.caller)
            .unwrap();
        world
            .registry
            .relocate_commit(World::reference(&prepared), &world.caller)
            .unwrap();
        *_cleanup.pending.borrow_mut() = None;
        assert_eq!(directory_identity(&new).unwrap(), identity);
        assert_eq!(
            std::fs::read_to_string(new.join("valuable-untracked.txt")).unwrap(),
            "preserve unrelated local work\n"
        );
        assert_eq!(store.get(&id).unwrap().unwrap(), rows_before);
        assert_eq!(store.components(&id).unwrap(), components_before);
        assert_eq!(
            store.generation(&id, current.number).unwrap().unwrap(),
            current
        );
        assert_eq!(
            store.generation(&id, previous.number).unwrap().unwrap(),
            previous
        );
        let status = deployments
            .status(None, None, Some(&id), &world.caller)
            .unwrap();
        assert_eq!(responses(&status), before_http);
        assert_eq!(
            native_processes(&status),
            before_native,
            "a source-origin move must not restart its independent serving processes"
        );
        assert_eq!(
            status
                .components
                .iter()
                .find(|component| component.name == "db")
                .unwrap()
                .binding
                .identity
                .as_deref(),
            Some(postgres.as_str())
        );
        assert_eq!(
            sql(&postgres, "SELECT value FROM origin_payload;"),
            "preserved user payload"
        );
        assert!(!owner_path.exists());
        let original = store
            .generation_origin(
                &id,
                if origin.worktree_path.ends_with("previous-origin") {
                    previous.number
                } else {
                    current.number
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(original.worktree_id, origin.worktree_id);
        assert_eq!(original.path, new);
    }
    deployments
        .control("stop", None, None, Some(&id), None, &world.caller)
        .unwrap();
    let started = deployments
        .control("start", None, None, Some(&id), None, &world.caller)
        .unwrap();
    assert!(
        responses(&started)
            .iter()
            .all(|row| row["version"] == "two")
    );
    let rollback = deployments
        .rollback(None, None, Some(&id), &world.caller)
        .unwrap();
    assert!(
        responses(&rollback)
            .iter()
            .all(|row| row["version"] == "one")
    );
    assert_eq!(
        sql(&postgres, "SELECT value FROM origin_payload;"),
        "preserved user payload"
    );
    assert!(!owner_path.exists());
}
