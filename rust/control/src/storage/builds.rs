//! A build is an exact storage artifact. Registration, use and release commit
//! together, so no scan can see an unleased half-registered target.
use super::{
    StorageService, blocked, change, conflict, db_error, fs, hash, invalid, json, locks,
    model::{Context, Locator, Record},
    native, next_sequence, parse, stable_id,
};
use crate::{
    access::Caller,
    database::{Database, DatabaseError, OptionalExtension, params},
};
use devcoordinator2_api::{
    ProtocolError,
    storage::{self as api, BuildAction as Action, BuildPurpose as Purpose},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const LEASE_MS: u64 = 15 * 60_000;
const HOUR: u64 = 3600;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ManagedBuild {
    pub(super) native_id: String,
    run_id: String,
    actor: String,
    purpose: Purpose,
    action: Action,
    expires_at_ms: u64,
    parent: (u64, u64),
    #[serde(default)]
    discovered: bool,
}

impl ManagedBuild {
    pub(super) fn idle_seconds(&self) -> u64 {
        match (self.action, self.purpose) {
            (Action::Succeeded, Purpose::OneOff) => 0,
            (Action::Succeeded, Purpose::Reusable) => 24 * HOUR,
            (Action::Succeeded, Purpose::Release) => u64::MAX,
            _ => 12 * HOUR,
        }
    }

    pub(super) fn retained(&self) -> bool {
        self.purpose == Purpose::Release && self.action == Action::Succeeded
    }

    fn transition(
        &mut self,
        p: &api::BuildRequest,
        actor: &str,
        now: u64,
    ) -> Result<(), ProtocolError> {
        if self.discovered
            && self.actor == "cargo-discovery"
            && ((p.action == Action::Begin && self.purpose == Purpose::Reusable)
                || (p.action == Action::Superseded && self.retained()))
        {
            self.actor = actor.to_owned();
        }
        if self.purpose != p.purpose || self.actor != actor {
            return Err(conflict("build_owner_changed"));
        }
        let same = self.run_id == p.run_id;
        match p.action {
            Action::Begin if same && self.action == Action::Begin => {}
            Action::Begin
                if !same && self.expires_at_ms <= now && self.purpose == Purpose::Reusable => {}
            Action::Renew | Action::Succeeded | Action::Failed
                if same && self.action == Action::Begin => {}
            Action::Superseded if self.retained() => {}
            _ => return Err(conflict("build_run_changed")),
        }
        self.run_id.clone_from(&p.run_id);
        self.action = if p.action == Action::Renew {
            Action::Begin
        } else {
            p.action
        };
        self.expires_at_ms = if self.action == Action::Begin {
            now.saturating_add(LEASE_MS)
        } else {
            now
        };
        Ok(())
    }
}

type Sources = BTreeMap<String, String>;
type BuildRoots = BTreeMap<PathBuf, Sources>;

fn build_roots(db: &Database) -> Result<BuildRoots, ProtocolError> {
    db.read(|c| {
        let mut q = c.prepare(
            "SELECT DISTINCT r.absolute_path,s.repository_id,s.name
            FROM project_roots r JOIN project_sources s USING(project_id)
            WHERE r.kind='build' ORDER BY r.absolute_path,s.repository_id",
        )?;
        let rows = q.query_map([], |r| {
            Ok((
                PathBuf::from(r.get::<_, String>(0)?).join("builds"),
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut roots = BuildRoots::new();
        for row in rows {
            let (path, id, name) = row?;
            roots.entry(path).or_default().insert(id, name);
        }
        Ok(roots)
    })
    .map_err(db_error)
}

// A reserved target name lets a bare producer select one registered source
// in a shared project. Never infer that source from binaries or dependencies.
fn source<'a>(
    path: &Path,
    sources: &'a Sources,
    producer: Option<&str>,
) -> Option<(&'a String, &'a String)> {
    let name = path.file_name()?.to_str()?;
    if let Some(binding) = name.strip_prefix("cargo--") {
        let (id, suffix) = binding.split_once("--")?;
        if suffix.is_empty() || producer.is_some_and(|p| p != id) {
            return None;
        }
        sources.get_key_value(id)
    } else if let Some(id) = producer {
        sources.get_key_value(id)
    } else if sources.len() == 1 {
        sources.first_key_value()
    } else {
        None
    }
}

fn owner(
    db: &Database,
    path: &Path,
    repo: &str,
    discovered: bool,
) -> Result<String, ProtocolError> {
    let roots = build_roots(db)?;
    let sources = path
        .parent()
        .and_then(|root| roots.get(root))
        .ok_or_else(|| blocked("outside_project_build_root"))?;
    source(path, sources, (!discovered).then_some(repo))
        .filter(|(id, _)| id.as_str() == repo)
        .map(|(_, name)| name.clone())
        .ok_or_else(|| blocked("build_owner_changed"))
}

/// Called during both targeted observations and the final native deletion check.
/// A project remap, replacement, hidden checkout or unrelated alias revokes use.
pub(super) fn validate(db: &Database, r: &Record, context: &Context) -> Result<(), ProtocolError> {
    let Some(build) = &r.cargo_build else {
        return Ok(());
    };
    let Locator::Directory {
        path,
        root,
        git_root: None,
        ..
    } = &r.locator
    else {
        return Err(blocked("build_scope_changed"));
    };
    let repo = r
        .artifact
        .repository_id
        .as_deref()
        .ok_or_else(|| blocked("ownership_unknown"))?;
    owner(db, path, repo, build.discovered)?;
    if path.parent() != Some(root)
        || fs::identity(root)? != build.parent
        || r.private_aliases.as_slice() != std::slice::from_ref(path)
        || r.artifact.kind != api::Kind::BuildOutput
        || r.artifact.effect != api::Effect::Rebuildable
        || !r.disposal_approved
        || r.artifact.ownership != "cleanup_owned"
        || context
            .worktrees
            .iter()
            .any(|(_, p)| path.starts_with(p) || p.starts_with(path))
        || context
            .repositories
            .iter()
            .any(|p| path.starts_with(&p.root) || p.root.starts_with(path))
        || context
            .roots
            .iter()
            .any(|p| p.path.starts_with(path) || path.starts_with(&p.path))
    {
        return Err(blocked("build_scope_changed"));
    }
    if build.expires_at_ms > context.now_ms {
        return Err(blocked("active_lease"));
    }
    if build.discovered && cargo_layout(path) != Some(build.purpose) {
        return Err(blocked("cargo_layout_changed"));
    }
    Ok(())
}

impl StorageService {
    pub fn build(
        &self,
        p: api::BuildRequest,
        caller: &Caller,
    ) -> Result<api::Artifact, ProtocolError> {
        let id = self.bind_build(&p, &caller.actor(), false)?;
        self.artifact(&id)
    }

    fn bind_build(
        &self,
        p: &api::BuildRequest,
        actor: &str,
        discovered: bool,
    ) -> Result<String, ProtocolError> {
        if p.run_id.len() != 32 || !p.run_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("invalid_build_run"));
        }
        let path = Path::new(&p.path);
        native::validate_root(path, &self.config, &self.database)?;
        let root = path
            .parent()
            .ok_or_else(|| invalid("invalid_storage_path"))?;
        let name = owner(&self.database, path, &p.repository_id, discovered)?;
        let parent = fs::identity(root)?;
        let (device, inode) = fs::identity(path)?;
        if device != parent.0
            || self
                .root_records()?
                .iter()
                .any(|r| r.path.starts_with(path) || path.starts_with(&r.path))
        {
            return Err(blocked("build_scope_changed"));
        }
        let now = self.now_ms();
        let loc = Locator::Directory {
            path: path.to_owned(),
            root: root.to_owned(),
            device,
            inode,
            git_root: None,
        };
        let mut seed =
            native::HostBackend::new(self.config.as_ref().clone(), self.database.clone())
                .candidate(
                    api::Kind::BuildOutput,
                    api::Effect::Rebuildable,
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .ok_or_else(|| invalid("invalid_storage_path"))?
                        .to_owned(),
                    loc,
                    &Context {
                        now_ms: now,
                        ..Context::default()
                    },
                )?;
        seed.resource_key = format!("fs:{device}:{inode}");
        seed.private_aliases.push(path.to_owned());
        seed.ancestor_keys = native::ancestors(&seed)?;
        seed.artifact.filesystem_id = Some(format!("fs-{device}"));
        seed.artifact.repository_id = Some(p.repository_id.clone());
        seed.artifact.repository_name = Some(name);
        seed.artifact.ownership = "cleanup_owned".into();
        seed.disposal_approved = true;
        seed.disposal_reason =
            Some("Disposable Cargo target under the registered project build root".into());
        let id=self.database.transaction(|c| {
            c.query_row("SELECT 1 FROM pg_advisory_xact_lock(hashtextextended($1,0))",
                [&seed.resource_key], |r|r.get::<_,i32>(0))?;
            locks::guard_build(c,&seed.resource_key,&seed.ancestor_keys)?;
            let previous=c.query_row(
                "SELECT record_json FROM storage_artifacts WHERE projection_resource_key=$1
                 AND removed_at_ms IS NULL AND record_json ? 'cargo_build' FOR UPDATE",
                [&seed.resource_key],|row|row.get::<_,String>(0)).optional()?;
            let mut r=if let Some(value)=previous {
                let mut old:Record=parse(&value).map_err(DatabaseError::Domain)?;
                if old.locator!=seed.locator || old.ancestor_keys!=seed.ancestor_keys ||
                    old.artifact.repository_id!=seed.artifact.repository_id {
                    return Err(DatabaseError::Domain(conflict("build_identity_changed")))
                }
                let state=old.cargo_build.as_mut()
                    .ok_or_else(||DatabaseError::Domain(conflict("build_not_managed")))?;
                if discovered || (state.run_id==p.run_id && state.purpose==p.purpose
                    && state.actor==actor && state.action==p.action && p.action!=Action::Begin) {
                    return Ok(old.artifact.artifact_id);
                }
                state.transition(p,actor,now).map_err(DatabaseError::Domain)?;
                old.artifact.revision+=1;
                old
            } else {
                if p.action!=Action::Begin ||
                    (!discovered && !std::fs::read_dir(path).is_ok_and(|mut d|d.next().is_none())) {
                    return Err(DatabaseError::Domain(blocked("new_build_requires_empty_target")))
                }
                if c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM storage_artifacts WHERE removed_at_ms IS NULL AND
                       (projection_resource_key=$1 OR projection_ancestors @> jsonb_build_array($1::text)))",
                    [&seed.resource_key],|r|r.get::<_,bool>(0))? {
                    return Err(DatabaseError::Domain(blocked("build_already_tracked")))
                }
                // Filesystems reuse inode numbers. A new generation gets a new
                // artifact ID without losing the tombstone or old receipts.
                let native_id=std::mem::replace(&mut seed.artifact.artifact_id,
                    super::new_id("sa").map_err(DatabaseError::Domain)?);
                seed.cargo_build=Some(ManagedBuild{
                    native_id,
                    run_id:p.run_id.clone(),
                    actor:actor.to_owned(),
                    purpose:p.purpose,
                    action:if discovered{Action::Succeeded}else{Action::Begin},
                    expires_at_ms:if discovered{now}else{now.saturating_add(LEASE_MS)},
                    parent,
                    discovered
                });
                seed
            };
            if fs::identity(path).map_err(DatabaseError::Domain)?!=(device,inode) ||
                fs::identity(root).map_err(DatabaseError::Domain)?!=parent {
                return Err(DatabaseError::Domain(blocked("identity_changed")))
            }
            let state=r.cargo_build.as_ref().expect("bound build");
            let id=r.artifact.artifact_id.clone();
            let lease=api::Lease{
                lease_id:stable_id("sl-cargo-",id.as_bytes()),
                artifact_ids:vec![id.clone()],
                expires_at_ms:state.expires_at_ms
            };
            r.artifact.last_used_at_ms=Some(now);
            r.last_activity_signature.clear();
            r.artifact.verified_at_ms=None;
            r.artifact.group_name=Some(format!("Cargo {:?} · {:?}",state.purpose,state.action));
            r.blockers=if state.retained(){vec!["retained_release".into()]}else{Vec::new()};
            r.update_sequence=next_sequence(c)?;
            c.execute("INSERT INTO storage_artifacts(artifact_id,repository_id,kind,revision,record_json,updated_at_ms)
                VALUES($1,$2,'build_output',$3,$4,$5) ON CONFLICT(artifact_id) DO UPDATE SET
                revision=excluded.revision,record_json=excluded.record_json,updated_at_ms=excluded.updated_at_ms",
                params![id,p.repository_id,r.artifact.revision,json(&r).map_err(DatabaseError::Domain)?,now])?;
            c.execute("INSERT INTO storage_leases VALUES($1,$2,$3,$4) ON CONFLICT(lease_id) DO UPDATE SET
                lease_json=excluded.lease_json,expires_at_ms=excluded.expires_at_ms",
                params![lease.lease_id,actor,json(&lease).map_err(DatabaseError::Domain)?,lease.expires_at_ms])?;
            change(c,Some(&id),"cargo_build",actor,now,&json(&p.action).map_err(DatabaseError::Domain)?)?;
            Ok(id)
        }).map_err(db_error)?;
        if !discovered
            && matches!(
                p.action,
                Action::Succeeded | Action::Failed | Action::Superseded
            )
        {
            self.request_build_check();
        }
        Ok(id)
    }
}

// Bare cargo invocations have no trustworthy completion event. Only recognize
// isolated targets with Cargo's own cache markers and standard profile layout.
// Mixed parents and nonstandard layouts need an explicit producer binding.
fn cargo_layout(path: &Path) -> Option<Purpose> {
    use std::io::Read;
    fs::identity(path).ok()?;
    let marker = path.join("CACHEDIR.TAG");
    let regular = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
    if !regular(&marker) || !regular(&path.join(".rustc_info.json")) {
        return None;
    }
    let mut tag = [0; 43];
    std::fs::File::open(marker)
        .ok()?
        .read_exact(&mut tag)
        .ok()?;
    if &tag != b"Signature: 8a477f597d28d172789f06886806bc55" {
        return None;
    }
    let mut purpose = None;
    for item in std::fs::read_dir(path).ok()? {
        let entry = item.ok()?;
        let name = entry.file_name();
        let kind = entry.file_type().ok()?;
        match name.to_str()? {
            "CACHEDIR.TAG" | ".rustc_info.json" | ".cargo-lock" if kind.is_file() => {}
            "tmp" if kind.is_dir() && std::fs::read_dir(entry.path()).ok()?.next().is_none() => {}
            profile @ ("debug" | "release") if kind.is_dir() => {
                if !regular(&entry.path().join(".cargo-lock")) {
                    return None;
                }
                for dir in ["deps", ".fingerprint", "build"] {
                    fs::identity(&entry.path().join(dir)).ok()?;
                }
                if profile == "release" {
                    purpose = Some(Purpose::Release)
                } else {
                    purpose.get_or_insert(Purpose::Reusable);
                }
            }
            _ => return None,
        }
    }
    purpose
}

impl StorageService {
    fn discover_builds(&self, roots: &BuildRoots) -> Result<(), ProtocolError> {
        let known=self.database.read(|c|{
            let mut q=c.prepare("SELECT record_json#>>'{locator,path}' FROM storage_artifacts WHERE kind='build_output' AND removed_at_ms IS NULL AND record_json ? 'cargo_build'")?;
            Ok(q.query_map([],|r|r.get::<_,String>(0))?.collect::<Result<std::collections::BTreeSet<_>,_>>()?)
        }).map_err(db_error)?;
        for (root, sources) in roots {
            if fs::identity(root).is_err() {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let target = entry.path();
                let Some(path) = target.to_str() else {
                    continue;
                };
                if known.contains(path) {
                    continue;
                }
                let Some((repo, _)) = source(&target, sources, None) else {
                    continue;
                };
                let Some(purpose) = cargo_layout(&target) else {
                    continue;
                };
                let request = api::BuildRequest {
                    repository_id: repo.clone(),
                    path: path.into(),
                    run_id: hash(path.as_bytes())[..32].to_owned(),
                    purpose,
                    action: Action::Begin,
                };
                if let Err(e) = self.bind_build(&request, "cargo-discovery", true) {
                    tracing::debug!(code=%super::worker::storage_error_code(&e),"Cargo target could not be adopted");
                }
            }
        }
        Ok(())
    }

    /// Keep observations and deletion on the ordinary maintenance/admission
    /// lanes. A failed full-host pass cannot hold up an exact target.
    pub(super) fn maintain_builds(&self, discover: bool) -> Result<u64, ProtocolError> {
        let roots = build_roots(&self.database)?;
        if discover {
            self.discover_builds(&roots)?;
        }
        let pressures = roots
            .keys()
            .filter_map(|p| Some((p, super::capacity::pressure(p).ok()?)))
            .collect::<std::collections::BTreeMap<_, _>>();
        let pressure = pressures.values().copied().max().unwrap_or_default();
        let now = self.now_ms();
        let (batch, delay) = match pressure {
            2 => (24, 10_000),
            1 => (12, 30_000),
            _ => (4, 60_000),
        };
        let rows=self.database.read(|c|{
            let mut q=c.prepare("SELECT record_json,updated_at_ms FROM storage_artifacts a
                WHERE removed_at_ms IS NULL AND kind='build_output' AND record_json ? 'cargo_build'
                AND NOT projection_protected AND (record_json#>>'{cargo_build,expires_at_ms}')::numeric <= $1
                AND NOT EXISTS(SELECT 1 FROM storage_jobs j WHERE j.kind='revalidate' AND j.state IN ('queued','running','cancelling') AND j.request_json#>>'{input,artifact_id}'=a.artifact_id)
                ORDER BY updated_at_ms,artifact_id")?;
            Ok(q.query_map([now],|r|Ok((r.get::<_,String>(0)?,r.get::<_,u64>(1)?)))?.collect::<Result<Vec<_>,_>>()?)
        }).map_err(db_error)?;
        let mut due = Vec::new();
        for (value, updated) in rows {
            let r: Record = parse(&value)?;
            let build = r.cargo_build.as_ref().expect("query selected lifecycle");
            let a = &r.artifact;
            let at = a
                .last_used_at_ms
                .unwrap_or(a.observed_since_ms)
                .max(build.expires_at_ms)
                .saturating_add(build.idle_seconds().saturating_mul(1000));
            let stale = a
                .verified_at_ms
                .is_none_or(|t| now.saturating_sub(t) > super::OBSERVATION_FRESH_MS);
            if (at > now && !stale)
                || (r.blockers.iter().any(|b| b != "retained_release")
                    && now.saturating_sub(updated) < 15 * 60_000)
            {
                continue;
            }
            let bytes = a.allocated_bytes.unwrap_or_default();
            let Locator::Directory { root, .. } = &r.locator else {
                continue;
            };
            let level = pressures.get(root).copied().unwrap_or_default();
            due.push((
                at > now,
                std::cmp::Reverse(level),
                if level == 2 {
                    std::cmp::Reverse(bytes)
                } else {
                    std::cmp::Reverse(0)
                },
                updated,
                a.artifact_id.clone(),
                stale,
            ));
        }
        due.sort();
        let mut submitted = 0;
        for (_, _, _, _, id, stale) in due {
            if submitted >= batch {
                break;
            }
            match self.schedule_build(&id, stale) {
                Ok(true) => submitted += 1,
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(code=%super::worker::storage_error_code(&e),"Cargo retirement deferred")
                }
            }
        }
        Ok(delay)
    }

    fn schedule_build(&self, id: &str, stale: bool) -> Result<bool, ProtocolError> {
        let a = self.artifact(id)?;
        if a.safety == api::Safety::Protected
            || a.reasons.iter().any(|r| r == "active_lease")
            || a.removed_at_ms.is_some()
            || !self
                .cleanup_claimed(std::slice::from_ref(&a.artifact_id))?
                .is_empty()
        {
            return Ok(false);
        }
        let caller = super::worker::system_caller();
        if stale {
            self.revalidate(
                api::Revalidate {
                    artifact_id: id.into(),
                    expected_revision: a.revision,
                    idempotency_key: format!(
                        "cargo-observe-{id}-{}-{}",
                        a.revision,
                        self.now_ms() / 60_000
                    ),
                },
                &caller,
            )?;
            return Ok(true);
        }
        if !a.automatic_eligible {
            return Ok(false);
        }
        let plan = self.plan_for_repository(
            api::PlanRequest {
                atomic: None,
                artifact_ids: vec![id.into()],
                automatic: true,
                include_persistent_data: false,
            },
            &caller,
            a.repository_id.as_deref(),
        )?;
        if !plan.ready || plan.items.len() != 1 {
            return Ok(false);
        }
        self.start(
            api::Start {
                idempotency_key: format!("cargo-cleanup-{}", plan.plan_id),
                plan_id: plan.plan_id,
            },
            &caller,
        )?;
        Ok(true)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        automation_test_support::Fixture,
        docker::*,
        storage::{read_tests::service, worker::system_caller},
    };
    use std::{fs as disk, sync::Arc};

    #[derive(Default)]
    struct EmptyDocker {
        probe:
            std::sync::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    }
    impl DockerControl for EmptyDocker {
        fn invoke(&self, _: DockerInvocation) -> Result<DockerOutput, DockerError> {
            if let Some((entered, release)) = self.probe.lock().unwrap().take() {
                entered.send(()).unwrap();
                release
                    .recv_timeout(std::time::Duration::from_secs(20))
                    .unwrap();
            }
            Ok(DockerOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            })
        }
        fn spawn_follow_logs(&self, _: &ExactContainerId) -> Result<LogFollower, DockerError> {
            unreachable!()
        }
    }

    pub(in crate::storage) fn setup() -> (Fixture, StorageService, PathBuf) {
        let fixture = Fixture::new();
        let mut service = service(&fixture);
        service.backend = Arc::new(native::HostBackend::with_docker(
            fixture.config.clone(),
            fixture.database.clone(),
            Arc::new(EmptyDocker::default()),
        ));
        let base = fixture._temporary.path().join("project");
        let builds = base.join("builds");
        disk::create_dir_all(&builds).unwrap();
        fixture.database.transaction(|db|{
            db.execute("INSERT INTO projects(project_id,name,slug,created_at,updated_at,updated_by) VALUES('cargo','Cargo','cargo','t','t','fixture')",[])?;
            db.execute("INSERT INTO project_roots(project_id,root_id,kind,label,absolute_path) VALUES('cargo','build','build','Build',$1)",[base.to_str().unwrap()])?;
            db.execute("INSERT INTO project_sources(project_id,repository_id,name) VALUES('cargo','project-alpha','Project Alpha')",[])?;
            db.execute("UPDATE storage_scan_state SET coverage_json='[\"discovery_failed\"]' WHERE singleton=1",[])?;
            Ok(())
        }).unwrap();
        (fixture, service, builds)
    }

    pub(in crate::storage) fn begin(path: &Path, purpose: Purpose) -> api::BuildRequest {
        api::BuildRequest {
            path: path.to_str().unwrap().into(),
            run_id: "1".repeat(32),
            purpose,
            action: Action::Begin,
            repository_id: "project-alpha".into(),
        }
    }
    fn jobs(service: &StorageService) -> Vec<api::Job> {
        service
            .history(api::HistoryRequest {
                limit: Some(50),
                ..Default::default()
            })
            .unwrap()
            .jobs
    }
    pub(in crate::storage) fn profile(target: &Path) {
        let d = target.join("debug");
        for name in ["deps", "build", ".fingerprint"] {
            disk::create_dir_all(d.join(name)).unwrap();
        }
        disk::write(
            target.join("CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        disk::write(target.join(".rustc_info.json"), "{}").unwrap();
        disk::write(d.join(".cargo-lock"), "").unwrap();
        disk::write(d.join("deps/test-123"), "binary").unwrap();
        disk::hard_link(d.join("deps/test-123"), d.join("test")).unwrap();
    }
    struct Later(time::OffsetDateTime);
    impl crate::platform::Clock for Later {
        fn now_utc(&self) -> time::OffsetDateTime {
            self.0
        }
    }

    #[test]
    fn reusable_output_can_be_leased_during_its_native_revalidation() {
        use std::{sync::mpsc, time::Duration};
        let (fixture, mut service, builds) = setup();
        let target = builds.join("reusable-output");
        disk::create_dir(&target).unwrap();
        let caller = system_caller();
        let mut build = begin(&target, Purpose::Reusable);
        service.build(build.clone(), &caller).unwrap();
        profile(&target);
        build.action = Action::Succeeded;
        let finished = service.build(build, &caller).unwrap();
        // The build ended before this request. A lease now records later
        // use and makes the worker's bound observation stale.
        service.clock = Arc::new(Later(service.clock.now_utc() + time::Duration::minutes(1)));
        let id = finished.artifact_id.clone();
        let unrelated = crate::storage::read_tests::record("unrelated", service.now_ms());
        crate::storage::read_tests::save(&service, &unrelated);
        let check = service
            .revalidate(
                api::Revalidate {
                    artifact_id: id.clone(),
                    expected_revision: finished.revision,
                    idempotency_key: "check-reusable".into(),
                },
                &caller,
            )
            .unwrap();
        let (entered, ready) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let docker = EmptyDocker {
            probe: std::sync::Mutex::new(Some((entered, resume))),
        };
        service.backend = Arc::new(native::HostBackend::with_docker(
            fixture.config.clone(),
            fixture.database.clone(),
            Arc::new(docker),
        ));
        let request = |lease_id, duration_seconds| api::LeaseSet {
            artifact_ids: vec![id.clone()],
            lease_id,
            duration_seconds,
        };
        let lease = std::thread::scope(|scope| {
            let worker = scope.spawn(|| service.execute_queued_job_for_fixture(&check.job_id));
            ready.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(matches!(
                service.job(&check.job_id).unwrap().state,
                api::JobState::Running
            ));
            let protect = (|| -> Result<_, ProtocolError> {
                // Starting another build can change outputs. Unlike extending
                // protection, it must wait for this observation to finish.
                let mut next = begin(&target, Purpose::Reusable);
                next.run_id = "2".repeat(32);
                let error = service.build(next, &caller).unwrap_err();
                assert_eq!(error.code, devcoordinator2_api::ErrorCode::Busy);
                assert_eq!(error.message, "artifact_revalidation_in_progress");
                let recovery = error.recovery.unwrap();
                assert!(recovery.waitable && recovery.retryable);
                assert_eq!(
                    recovery.options[0].operation.as_deref(),
                    Some("storage.job.status")
                );
                assert_eq!(recovery.options[0].target.as_ref(), Some(&check.job_id));
                assert_eq!(service.artifact(&id)?.revision, finished.revision);
                let lease = service.lease(request(None, 21_600), &caller)?;
                let lease = service.lease(request(Some(lease.lease_id), 43_200), &caller)?;
                let held = service.artifact(&id)?;
                assert!(held.reasons.iter().any(|r| r == "active_lease"));
                assert!(
                    !held.deletable && !held.automatic_eligible && held.verified_at_ms.is_none()
                );
                for error in [
                    service
                        .lease(
                            api::LeaseSet {
                                artifact_ids: vec!["unrelated".into()],
                                lease_id: Some(lease.lease_id.clone()),
                                duration_seconds: 86_400,
                            },
                            &caller,
                        )
                        .unwrap_err(),
                    service
                        .lease(request(Some(lease.lease_id.clone()), 1), &caller)
                        .unwrap_err(),
                    service
                        .release_lease(
                            api::LeaseRelease {
                                lease_id: lease.lease_id.clone(),
                            },
                            &caller,
                        )
                        .unwrap_err(),
                ] {
                    assert_eq!(error.message, "artifact_revalidation_in_progress");
                    let advice = error.recovery.expect("identify the actual reader");
                    assert!(advice.waitable && !advice.retryable);
                    assert_eq!(
                        advice.options[0].operation.as_deref(),
                        Some("storage.job.status")
                    );
                    assert_eq!(advice.options[0].target.as_ref(), Some(&check.job_id));
                }
                assert_eq!(service.record("unrelated")?.artifact.revision, 1);
                Ok(lease)
            })();
            release.send(()).unwrap();
            worker.join().unwrap().unwrap();
            protect.expect("a read-only check must permit protection of this reusable target")
        });
        let result = service.job(&check.job_id).unwrap();
        assert!(matches!(result.state, api::JobState::Failed));
        assert_eq!(result.receipts.len(), 1);
        assert_eq!(result.receipts[0].artifact_id, id);
        assert_eq!(result.receipts[0].status, "blocked");
        assert_eq!(result.error_code.as_deref(), Some("artifact_changed"));
        let latest = service.record(&id).unwrap();
        assert_eq!(latest.artifact.last_used_at_ms, Some(service.now_ms()));
        assert!(latest.artifact.revision > finished.revision);
        let held = service.artifact(&id).unwrap();
        assert!(held.reasons.iter().any(|r| r == "active_lease"));
        assert!(!held.deletable && !held.automatic_eligible && held.verified_at_ms.is_none());
        assert_eq!(lease.expires_at_ms, service.now_ms() + 43_200_000);
        assert!(target.join("debug/test").is_file());
        service
            .release_lease(
                api::LeaseRelease {
                    lease_id: lease.lease_id,
                },
                &caller,
            )
            .unwrap();
        let released = service.artifact(&id).unwrap();
        assert!(!released.reasons.iter().any(|r| r == "active_lease"));
        assert!(!released.deletable && released.verified_at_ms.is_none());
    }
    #[test]
    fn register_lease_and_retire_with_failed_global_discovery() {
        let (_fixture, service, builds) = setup();
        let target = builds.join("custom-test");
        disk::create_dir(&target).unwrap();
        let caller = system_caller();
        let mut p = begin(&target, Purpose::OneOff);
        let active = service.build(p.clone(), &caller).unwrap();
        assert_eq!(active.safety, api::Safety::InUse);
        profile(&target);
        service.maintain_builds(true).unwrap();
        assert!(jobs(&service).is_empty());
        // A crashed producer never sends a terminal event. Time starts at
        // lease expiry, and expiration alone cannot authorize an unlink.
        let mut later = service.clone();
        later.clock = Arc::new(Later(service.clock.now_utc() + time::Duration::minutes(16)));
        let interrupted = later.artifact(&active.artifact_id).unwrap();
        assert_eq!(
            interrupted.eligible_at_ms,
            Some(service.now_ms() + LEASE_MS + 43_200_000)
        );
        assert!(!interrupted.deletable);
        p.action = Action::Renew;
        service.build(p.clone(), &caller).unwrap();
        p.action = Action::Succeeded;
        let mut stale = p.clone();
        stale.run_id = "2".repeat(32);
        assert!(service.build(stale, &caller).is_err());
        let done = service.build(p, &caller).unwrap();
        assert_eq!(done.eligible_at_ms, Some(service.now_ms()));
        assert!(!done.deletable);
        service.maintain_builds(false).unwrap();
        service.maintain_builds(false).unwrap();
        let queued = jobs(&service);
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].kind, "revalidate");
        assert!(target.exists());
    }
    #[test]
    fn discovered_caches_and_release_handover_have_different_deadlines() {
        let (_fixture, service, builds) = setup();
        let caller = system_caller();
        let target = builds.join("stable177-workspace");
        profile(&target);
        let mixed = builds.join("other");
        profile(&mixed);
        disk::write(mixed.join("Cargo.toml"), "source").unwrap();
        let other = builds.parent().unwrap().join("outside");
        disk::create_dir(&other).unwrap();
        for refused in [&mixed, &other] {
            assert!(
                service
                    .build(begin(refused, Purpose::Reusable), &caller)
                    .is_err()
            );
        }
        service
            .discover_builds(&build_roots(&service.database).unwrap())
            .unwrap();
        let inv = service.inventory(api::List::default()).unwrap();
        assert_eq!(inv.total, 1);
        assert_eq!(
            inv.artifacts[0].eligible_at_ms,
            Some(service.now_ms() + 86_400_000)
        );
        let mut p = begin(&target, Purpose::Reusable);
        service.build(p.clone(), &caller).unwrap();
        p.action = Action::Failed;
        assert_eq!(
            service.build(p, &caller).unwrap().eligible_at_ms,
            Some(service.now_ms() + 43_200_000)
        );

        // Adding a second repository invalidates earlier implicit ownership.
        // A producer can still name an exact repository in a shared root.
        let second = builds.parent().unwrap().join("beta");
        service.database.transaction(|db| {
            db.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES('project-beta',$1,'Project Beta','t',1,'t')", [second.to_str().unwrap()])?;
            db.execute("INSERT INTO project_sources(project_id,repository_id,name) VALUES('cargo','project-beta','Project Beta')",[])?;
            Ok(())
        }).unwrap();
        assert!(owner(&service.database, &target, "project-alpha", true).is_err());
        let bound = builds.join("cargo--project-beta--workspace");
        assert!(owner(&service.database, &bound, "project-alpha", false).is_err());
        for name in ["ambiguous", "cargo--unknown--job", "cargo--project-alpha--"] {
            profile(&builds.join(name));
        }
        profile(&bound);
        service
            .discover_builds(&build_roots(&service.database).unwrap())
            .unwrap();
        let inv = service.inventory(api::List::default()).unwrap();
        assert_eq!(inv.total, 2);
        assert!(
            inv.artifacts
                .iter()
                .any(|a| a.name == "cargo--project-beta--workspace"
                    && a.repository_id.as_deref() == Some("project-beta"))
        );
        let release = builds.join("release-1");
        disk::create_dir(&release).unwrap();
        let mut p = begin(&release, Purpose::Release);
        service.build(p.clone(), &caller).unwrap();
        p.action = Action::Succeeded;
        let held = service.build(p.clone(), &caller).unwrap();
        assert!(held.reasons.iter().any(|s| s == "retained_release"));
        p.action = Action::Superseded;
        p.run_id = "3".repeat(32);
        assert_eq!(
            service.build(p, &caller).unwrap().eligible_at_ms,
            Some(service.now_ms() + 43_200_000)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires root for complete /proc visibility and a disposable non-root PostgreSQL fixture"]
    fn native_retirement_removes_only_the_finished_target() {
        assert_native_retirement(|_| {});
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires root, a disposable non-root PostgreSQL fixture and a million directory entries"]
    fn native_retirement_checks_a_large_incremental_build() {
        assert_native_retirement(|target| {
            // Cross the normal tree limit without allocating a million inodes.
            // Each simulated crate has one object shared across many sessions.
            let cache = target.join("debug/incremental");
            disk::create_dir(&cache).unwrap();
            for index in 0..1_000 {
                let dir = cache.join(index.to_string());
                disk::create_dir(&dir).unwrap();
                let object = dir.join("first.o");
                disk::write(&object, b"object").unwrap();
                for n in 1..1_000 {
                    disk::hard_link(&object, dir.join(format!("{n}.o"))).unwrap();
                }
            }
            assert_eq!(
                crate::storage::fs::measure(target).unwrap_err().message,
                "directory_entry_limit"
            );
        });
    }

    fn assert_native_retirement(add_outputs: impl FnOnce(&Path)) {
        let (_fixture, service, builds) = setup();
        let target = builds.join("custom-test");
        disk::create_dir(&target).unwrap();
        let caller = system_caller();
        let mut p = begin(&target, Purpose::OneOff);
        service.build(p.clone(), &caller).unwrap();
        profile(&target);
        add_outputs(&target);
        let sibling = builds.join("keep");
        disk::create_dir(&sibling).unwrap();
        p.action = Action::Succeeded;
        let done = service.build(p, &caller).unwrap();
        for kind in ["revalidate", "cleanup"] {
            service.maintain_builds(false).unwrap();
            let job = jobs(&service)
                .into_iter()
                .find(|j| j.kind == kind)
                .expect(kind);
            service.execute_queued_job_for_fixture(&job.job_id).unwrap();
            let result = service.job(&job.job_id).unwrap();
            assert!(
                matches!(result.state, api::JobState::Completed),
                "{result:?}"
            );
        }
        assert!(!target.exists());
        assert!(sibling.is_dir());
        assert!(
            service
                .artifact(&done.artifact_id)
                .unwrap()
                .removed_at_ms
                .is_some()
        );
    }
}
