//! Real Git and authority fixture for the Project Explorer browser journey.
use devcoordinator2_api::ClientKind;
use devcoordinator2_control::{
    access::Caller,
    control_plane::ControlPlane,
    daemon::OperationExecutor,
    database::{Database, OptionalExtension},
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

const NATIVE_MARKER: &str = "project-console-fixture-v1\n";

/// The root process owns only this fresh marker-bound fixture. The browser and
/// repository commands use the actual configured nonroot execution account.
pub struct NativeFixture {
    root: PathBuf,
    uid: u32,
    gid: u32,
}
impl NativeFixture {
    pub fn admit(root: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        use std::os::unix::fs::MetadataExt;
        if unsafe { libc::geteuid() } != 0 {
            return Err("native Console fixture requires the root-daemon boundary".into());
        }
        if !root.is_absolute() || root.canonicalize()? != root {
            return Err("native fixture root must be canonical".into());
        }
        let configured = PathBuf::from(
            std::env::var_os("DEVCOORDINATOR2_PROJECT_CONSOLE_TEST_ROOT")
                .ok_or("explicit native fixture root is required")?,
        );
        if configured != root {
            return Err("native fixture root does not match the exact configured root".into());
        }
        let (uid, gid) = execution_identity()?;
        let marker = root.join("project-console-fixture.marker");
        if !marker.symlink_metadata()?.is_file()
            || std::fs::read_to_string(&marker)? != NATIVE_MARKER
        {
            return Err("native Console fixture marker is invalid".into());
        }
        if root.metadata()?.uid() != uid {
            return Err("native fixture root must belong to the nonroot harness owner".into());
        }
        let entries = std::fs::read_dir(root)?.collect::<Result<Vec<_>, _>>()?;
        if entries.len() != 1 || entries[0].file_name() != "project-console-fixture.marker" {
            return Err(
                "native Console fixture root must be new and contain only its marker".into(),
            );
        }
        for (name, relative) in [
            ("TMPDIR", "tmp"),
            ("DEVCOORDINATOR2_TEST_POSTGRES_ROOT", "postgres"),
        ] {
            let expected = root.join(relative);
            if std::env::var_os(name).map(PathBuf::from).as_ref() != Some(&expected) {
                return Err(format!("{name} must name its exact fixture child").into());
            }
            std::fs::create_dir(&expected)?;
            own_tree(&expected, uid, gid)?;
        }
        Ok(Self {
            root: root.to_owned(),
            uid,
            gid,
        })
    }
}
impl Drop for NativeFixture {
    fn drop(&mut self) {
        if self
            .root
            .join("project-console-fixture.marker")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
            && std::fs::read_to_string(self.root.join("project-console-fixture.marker"))
                .is_ok_and(|text| text == NATIVE_MARKER)
        {
            // Return generated files to the harness only after workers and the
            // exact disposable PostgreSQL cluster have been stopped.
            let _ = own_tree(&self.root, self.uid, self.gid);
        }
    }
}
fn execution_identity() -> Result<(u32, u32), Box<dyn std::error::Error>> {
    if unsafe { libc::geteuid() } != 0 {
        return Ok(unsafe { (libc::geteuid(), libc::getegid()) });
    }
    let uid = std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_UID")?.parse::<u32>()?;
    let gid = std::env::var("DEVCOORDINATOR2_TEST_POSTGRES_GID")?.parse::<u32>()?;
    if uid == 0 {
        return Err("native fixture execution identity must be nonroot".into());
    }
    Ok((uid, gid))
}
fn own_tree(path: &Path, uid: u32, gid: u32) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let metadata = path.symlink_metadata()?;
    if (metadata.uid(), metadata.gid()) != (uid, gid) {
        let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        if unsafe { libc::lchown(name.as_ptr(), uid, gid) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)? {
            own_tree(&entry?.path(), uid, gid)?;
        }
    }
    Ok(())
}
fn git(root: &Path, arguments: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    let mut command = if unsafe { libc::geteuid() } == 0 {
        let scope = PathBuf::from(
            std::env::var_os("DEVCOORDINATOR2_PROJECT_CONSOLE_TEST_ROOT")
                .ok_or("native fixture Git requires an explicit root")?,
        );
        if !root.starts_with(&scope)
            || std::fs::read_to_string(scope.join("project-console-fixture.marker"))?
                != NATIVE_MARKER
        {
            return Err("native fixture Git is outside its marker-owned scope".into());
        }
        let (uid, gid) = execution_identity()?;
        own_tree(root, uid, gid)?;
        for ancestor in root
            .ancestors()
            .skip(1)
            .take_while(|path| path.starts_with(&scope))
        {
            use std::os::unix::ffi::OsStrExt;
            let path = std::ffi::CString::new(ancestor.as_os_str().as_bytes())?;
            if unsafe { libc::lchown(path.as_ptr(), uid, gid) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        let mut command = Command::new("/usr/bin/setpriv");
        command.args([
            format!("--reuid={uid}"),
            format!("--regid={gid}"),
            "--init-groups".into(),
            "--reset-env".into(),
            "--".into(),
            "/usr/bin/git".into(),
        ]);
        command
    } else {
        Command::new("/usr/bin/git")
    };
    let result = command
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "user.name=Explorer fixture",
            "-c",
            "user.email=fixture@example.test",
        ])
        .args(arguments)
        .output()?;
    if !result.status.success() {
        return Err("fixture Git operation failed".into());
    }
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

pub struct NoHostDocker;
impl devcoordinator2_control::docker::DockerControl for NoHostDocker {
    fn invoke(
        &self,
        input: devcoordinator2_control::docker::DockerInvocation,
    ) -> Result<
        devcoordinator2_control::docker::DockerOutput,
        devcoordinator2_control::docker::DockerError,
    > {
        if input.args().first().and_then(|arg| arg.to_str()) != Some("ps") {
            return Err(devcoordinator2_control::docker::DockerError::Command(
                "native fixture refuses host Docker effects".into(),
            ));
        }
        Ok(devcoordinator2_control::docker::DockerOutput {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        })
    }
    fn spawn_follow_logs(
        &self,
        _: &devcoordinator2_control::docker::ExactContainerId,
    ) -> Result<
        devcoordinator2_control::docker::LogFollower,
        devcoordinator2_control::docker::DockerError,
    > {
        Err(devcoordinator2_control::docker::DockerError::Command(
            "native fixture has no host containers".into(),
        ))
    }
}

fn repo(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(path)?;
    git(path, &["init", "-q", "-b", "main"])?;
    std::fs::write(
        path.join("README.md"),
        "Project Explorer integration fixture\n",
    )?;
    git(path, &["add", "README.md"])?;
    git(path, &["commit", "-q", "-m", "Initial source"])?;
    Ok(())
}

/// Seed real build allocations on the separate build drive. The storage
/// worker starts after fixture creation, so finish the two targeted reads
/// here and let the browser launch the actual removal through the worker.
fn cleanup_outputs(
    plane: &ControlPlane,
    caller: &Caller,
    project_id: &str,
    repository_id: &str,
    worktree_id: &str,
    build: &Path,
) -> Result<Value, Box<dyn std::error::Error>> {
    use devcoordinator2_api::storage::{
        BuildAction, BuildPurpose, BuildRequest, JobState, Revalidate,
    };
    let storage = plane.storage();
    let mut result = json!({});
    for (index, ownership) in ["exclusive", "shared"].into_iter().enumerate() {
        let path = build
            .join("builds")
            .join(format!("cargo--{repository_id}--{ownership}"));
        std::fs::create_dir_all(&path)?;
        own_tree(&path, caller.uid, caller.gid)?;
        let request = BuildRequest {
            repository_id: repository_id.to_owned(),
            path: path.to_str().ok_or("fixture build path")?.to_owned(),
            run_id: format!("{:032x}", index + 1),
            purpose: BuildPurpose::Reusable,
            action: BuildAction::Begin,
        };
        storage.build(request.clone(), caller)?;
        std::fs::write(
            path.join("check-report.json"),
            json!({"output":ownership}).to_string(),
        )?;
        own_tree(&path, caller.uid, caller.gid)?;
        let artifact = storage.build(
            BuildRequest {
                action: BuildAction::Succeeded,
                ..request
            },
            caller,
        )?;
        let job = storage.revalidate(
            Revalidate {
                artifact_id: artifact.artifact_id.clone(),
                expected_revision: artifact.revision,
                idempotency_key: format!("measure-{ownership}"),
            },
            caller,
        )?;
        storage.execute_job(&job.job_id)?;
        let job = storage.job(&job.job_id)?;
        if !matches!(job.state, JobState::Completed) {
            return Err(format!("fixture build measurement failed: {:?}", job.error_code).into());
        }
        let artifact = storage.artifact(&artifact.artifact_id)?;
        let bytes = artifact
            .allocated_bytes
            .ok_or("fixture build measurement missing")?;
        let checkout = plane.execute(
            "project.checkout.get",
            json!({"project_id":project_id,"worktree_id":worktree_id}),
            caller,
        )?;
        plane.execute(
            "project.checkout.artifact.adopt",
            json!({
                "project_id": project_id, "worktree_id": worktree_id,
                "artifact_id": artifact.artifact_id, "ownership": ownership,
                "expected_checkout_revision": checkout["revision"],
                "expected_artifact_revision": artifact.revision, "expected_revision": 0,
                "idempotency_key": format!("adopt-{ownership}"),
            }),
            caller,
        )?;
        result[ownership] = json!({"path":path, "id":artifact.artifact_id, "bytes":bytes});
    }
    plane.execute(
        "project.refresh",
        json!({
            "project_id":project_id,"include_remote":false,"idempotency_key":"fixture-build-refresh"
        }),
        caller,
    )?;
    run_jobs(plane)?;
    Ok(result)
}

pub fn seed(
    root: &Path,
    plane: &ControlPlane,
    database: &Database,
) -> Result<Value, Box<dyn std::error::Error>> {
    let source = root.join("projects/hdlripper");
    let build = root.join("build/projects/hdlripper");
    let primary = source.join("repos/core/primary");
    let docs = source.join("repos/docs/primary");
    let feature = source.join("repos/core/worktrees/clock-divider-drag");
    repo(&primary)?;
    repo(&docs)?;
    std::fs::create_dir_all(&build)?;
    let current_generation = build.join("deployments/web/current");
    let rollback_generation = build.join("deployments/web/rollback");
    std::fs::create_dir_all(&current_generation)?;
    std::fs::create_dir_all(&rollback_generation)?;
    let remote = root.join("upstream.git");
    std::fs::create_dir_all(&remote)?;
    git(&remote, &["init", "--bare", "-q", "-b", "main"])?;
    git(
        &primary,
        &[
            "remote",
            "add",
            "origin",
            remote.to_str().ok_or("fixture path")?,
        ],
    )?;
    git(&primary, &["push", "-q", "-u", "origin", "main"])?;
    git(
        &primary,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "codex/clock-divider-drag",
            feature.to_str().ok_or("fixture path")?,
        ],
    )?;
    std::fs::write(
        feature.join("drag.txt"),
        "Drag preserves attached signals and labels.\n",
    )?;
    git(&feature, &["add", "drag.txt"])?;
    git(
        &feature,
        &["commit", "-q", "-m", "Preserve connections while dragging"],
    )?;
    git(&feature, &["push", "-q", "-u", "origin", "HEAD"])?;
    git(&primary, &["branch", "codex/waveform-export"])?;
    std::fs::write(
        primary.join("unsaved-notes.txt"),
        "Dirty primary work must survive cleanup.\n",
    )?;
    let (uid, gid) = execution_identity()?;
    let caller = Caller {
        via_edge: false,
        pid: std::process::id(),
        uid,
        gid,
        client_kind: ClientKind::Other,
        model: None,
        effort: None,
        client_session: None,
        work: None,
        identity: None,
    };
    let registered = plane.registry().register(&primary, uid, gid)?;
    let feature_record = plane.registry().register(&feature, uid, gid)?;
    let safe = source.join("repos/core/worktrees/safe-cleanup");
    let dirty = source.join("repos/core/worktrees/dirty-cleanup");
    for (path, branch) in [
        (&safe, "codex/safe-cleanup"),
        (&dirty, "codex/dirty-cleanup"),
    ] {
        git(
            &primary,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                branch,
                path.to_str().ok_or("fixture path")?,
            ],
        )?;
        git(path, &["push", "-q", "-u", "origin", "HEAD"])?;
    }
    std::fs::write(
        dirty.join("approved-draft.txt"),
        "This exact disposable draft is removed only after its displayed administrator approval.\n",
    )?;
    if unsafe { libc::geteuid() } == 0 {
        own_tree(&dirty, uid, gid)?;
    }
    let safe_record = plane.registry().register(&safe, uid, gid)?;
    let dirty_record = plane.registry().register(&dirty, uid, gid)?;

    let docs_record = plane.registry().register(&docs, uid, gid)?;
    let configured = plane.execute("project.configure",json!({"expected_revision":0,"name":"HDL Ripper","slug":"hdlripper","roots":[{"kind":"source","label":"Source","path":source},{"kind":"build","label":"Build","path":build}],"repositories":[{"repository_id":registered.repository_id,"name":"core","default_branch":"main","physical_repository_ids":[registered.repository_id]},{"repository_id":docs_record.repository_id,"name":"docs","default_branch":"main","physical_repository_ids":[docs_record.repository_id]}]}),&caller)?;
    let project_id = configured
        .get("project")
        .and_then(|p| p.get("project_id"))
        .or_else(|| configured.get("project_id"))
        .and_then(Value::as_str)
        .ok_or("configure lacks project ID")?
        .to_owned();
    let rid = registered.repository_id.clone();
    let did = docs_record.repository_id.clone();
    let wid = registered.worktree_id.clone();
    let primary_path = primary.to_string_lossy().into_owned();
    database.transaction(move|c|{
        for (id,email) in [("u3333333333333333","operator@example.test"),("u4444444444444444","outsider@example.test")] {
            c.execute("INSERT INTO users(user_id,email,administrator,created_at,created_by) VALUES($1,$2,0,'now','fixture')",devcoordinator2_control::database::params![id,email])?;
        }
        c.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,created_at,created_by_uid,client,updated_at) VALUES('d3333333333333333',$1,$2,'fixture-access','checkout','fixture','{}','stopped','now',$3,'other','now')",devcoordinator2_control::database::params![rid,wid,uid])?;
        c.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,created_at,created_by_uid,client,updated_at) VALUES('d4444444444444444',$1,$2,'docs-access','checkout','fixture','{}','stopped','now',$3,'other','now')",devcoordinator2_control::database::params![did,docs_record.worktree_id,uid])?;
        c.execute("UPDATE deployments SET current_generation=2,previous_generation=1 WHERE deployment_id='d3333333333333333'",[])?;
        c.execute("INSERT INTO generations(deployment_id,number,commit_hash,dirty,path,fingerprint,created_at,state) VALUES('d3333333333333333',1,'fixture-rollback',0,$1,'fixture','now','rollback'),('d3333333333333333',2,'fixture-current',0,$2,'fixture','now','current')",devcoordinator2_control::database::params![rollback_generation.to_string_lossy().into_owned(),current_generation.to_string_lossy().into_owned()])?;
        c.execute("INSERT INTO generation_source_origins(deployment_id,number,worktree_id,path) VALUES('d3333333333333333',1,$1,$2),('d3333333333333333',2,$1,$2)",devcoordinator2_control::database::params![wid,primary_path])?;
        for dep in ["d3333333333333333","d4444444444444444"] {
            for (u,role) in [("u2222222222222222","viewer"),("u3333333333333333","operator")] {c.execute("INSERT INTO grants VALUES($1,$2,$3,'now','fixture')",devcoordinator2_control::database::params![u,dep,role])?;}
        }
        Ok(())
    })?;
    let job=plane.execute("project.refresh",json!({"project_id":project_id,"include_remote":false,"idempotency_key":"fixture-seed-refresh"}),&caller)?;
    run_jobs(plane)?;
    let outputs = if unsafe { libc::geteuid() } == 0 {
        let result = cleanup_outputs(
            plane,
            &caller,
            &project_id,
            &registered.repository_id,
            &safe_record.worktree_id,
            &build,
        )?;
        own_tree(&root.join("build"), uid, gid)?;
        Some(result)
    } else {
        None
    };
    let status = plane.execute("project.status", json!({"project_id":project_id}), &caller)?;
    if let Some(branch) = status["branches"].as_array().and_then(|rows| {
        rows.iter()
            .find(|b| b["branch_name"] == "codex/clock-divider-drag")
    }) {
        plane.execute("project.branch.update",json!({"project_id":project_id,"branch_id":branch["branch_id"],"expected_revision":branch["revision"],"intent":"Make clock dividers easier to reposition","outcome":"Dragging preserves connections and labels","owner":"UI agent","lifecycle":"ready"}),&caller)?;
    }
    Ok(
        json!({"project_id":project_id,"repository_id":registered.repository_id,"feature_worktree_id":feature_record.worktree_id,"primary":primary,"feature":feature,"build":build,"refresh_job":job,"safe_worktree_id":safe_record.worktree_id,"dirty_worktree_id":dirty_record.worktree_id,"safe":safe,"dirty":dirty,"cleanup_outputs": outputs,"native":unsafe{libc::geteuid()}==0}),
    )
}
// The fixture bridge serves requests serially. Advance one maintenance unit on
// each event wait so a previous page's refresh cannot monopolize new reads.
pub fn advance_jobs(plane: &ControlPlane) -> Result<(), Box<dyn std::error::Error>> {
    use devcoordinator2_control::maintenance::{Budget, JobStatus};
    let mut budget = Budget::new(std::time::Duration::from_secs(5), 256, 262144);
    let result = plane.project().refresh_step(&mut budget);
    if let JobStatus::Failed { .. } = result.status {
        return Err("fixture project refresh failed".into());
    }
    if unsafe { libc::geteuid() } != 0 {
        let review = plane.database().read(|connection| {
            Ok(connection.query_row(
                "SELECT job_id FROM storage_jobs WHERE kind='checkout_review' AND state IN('queued','running') ORDER BY created_at_ms,job_id LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            ).optional()?)
        })?;
        if let Some(review) = review {
            plane
                .storage()
                .execute_checkout_review_for_fixture(&review)?;
        }
    }
    Ok(())
}

fn run_jobs(plane: &ControlPlane) -> Result<(), Box<dyn std::error::Error>> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
    for _ in 0..256 {
        advance_jobs(plane)?;
        let pending = plane.database().read(|connection| {
            Ok(connection.query_row(
                "SELECT count(*) FROM project_jobs WHERE state IN('queued','running')",
                [],
                |row| row.get::<_, u64>(0),
            )?)
        })?;
        let pending_reviews=plane.database().read(|connection|Ok(connection.query_row("SELECT count(*) FROM storage_jobs WHERE kind='checkout_review' AND state IN('queued','running')",[],|row|row.get::<_,u64>(0))?))?;
        if pending == 0 && (unsafe { libc::geteuid() } == 0 || pending_reviews == 0) {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err("fixture project refresh deadline".into());
        }
    }
    Err("fixture project refresh step bound".into())
}
