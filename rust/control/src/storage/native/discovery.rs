//! Scan continuations keep filesystem enumeration and measurement off request turns.
mod checkpoints;
use super::HostBackend;
use crate::storage::{
    fs,
    model::{Context, Discovery},
    scan_pages::SourcePriority,
    unavailable,
};
use checkpoints::{Capture, Resume, ResumeStep};
use devcoordinator2_api::{ProtocolError, storage as api};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub struct DiscoveryBudget {
    pub entries: usize,
    pub elapsed: Duration,
}
impl Default for DiscoveryBudget {
    fn default() -> Self {
        Self {
            entries: 256,
            elapsed: Duration::from_millis(25),
        }
    }
}

#[derive(Default)]
pub struct DiscoveryCursor {
    host: Option<HostScan>,
    pub(super) complete: bool,
}

impl DiscoveryCursor {
    pub(in crate::storage) fn oldest_source_at_ms(&self) -> Option<u64> {
        self.host.as_ref()?.sources.oldest_source_at_ms
    }

    pub(crate) fn phase(&self) -> &'static str {
        match self
            .host
            .as_ref()
            .map(|state| state.phase)
            .unwrap_or_default()
        {
            0 => "container_snapshot",
            1 => "source_roots",
            2 => "test_evidence",
            3 => "container_inventory",
            4 => "retained_backing",
            _ => "finalizing",
        }
    }
}

struct HostScan {
    context: Context,
    result: Discovery,
    sources: SourceCursor,
    phase: u8,
    evidence: super::evidence::EvidenceCursor,
    finalize_index: usize,
}

#[derive(Clone)]
struct SourceRoot {
    path: PathBuf,
    git: Option<PathBuf>,
    checkout: Option<super::configured::Checkout>,
    repository_id: Option<String>,
    repository_name: Option<String>,
    kind: Option<api::Kind>,
    group_id: Option<String>,
    group_name: Option<String>,
    worktree: bool,
}
struct Candidate {
    root: SourceRoot,
    path: PathBuf,
    kind: api::Kind,
    recognized: bool,
    next_output: Option<String>,
}
type SourceTraversal = (SourceRoot, Vec<(PathBuf, std::fs::ReadDir, usize)>);
struct SourceCursor {
    /// Age is also required for checkouts that emitted only tracked exceptions.
    oldest_source_at_ms: Option<u64>,
    roots: VecDeque<SourceRoot>,
    unchecked: VecDeque<SourceRoot>,
    deferred: BTreeMap<(SourcePriority, usize), SourceRoot>,
    current: Option<SourceTraversal>,
    pending: Option<(Candidate, fs::MeasurementCursor, u64)>,
    capture: Option<Capture>,
    measurements: std::collections::BTreeMap<String, String>,
    resume: Option<Resume>,
    recapture: bool,
    traced_dependencies: Option<Candidate>,
    had_gap: bool,
}

fn tracked_source_directory(
    root: &SourceRoot,
    path: &std::path::Path,
    context: &Context,
) -> Result<bool, ProtocolError> {
    let Some(git) = root.git.as_ref() else {
        return Ok(false);
    };
    let checkout = if root.worktree { &root.path } else { git };
    super::contains_tracked_source(checkout, path, context)
}

fn classify_unconfigured_directory(
    name: &str,
    tracked_source: Option<bool>,
) -> Option<(api::Kind, bool)> {
    match name {
        "dist" | "build" | "bazel-out" | ".next" => tracked_source
            .filter(|tracked| !tracked)
            .map(|_| (api::Kind::BuildOutput, false)),
        _ => None,
    }
}

impl SourceCursor {
    fn new(context: &Context) -> Self {
        let mut roots = VecDeque::new();
        let mut visited = BTreeSet::new();
        for repository in context
            .repositories
            .iter()
            .filter(|_| context.scan_root.is_none())
        {
            if context
                .scan_repository_id
                .as_ref()
                .is_some_and(|id| id != &repository.id)
            {
                continue;
            }
            for path in std::iter::once(&repository.root).chain(
                context
                    .worktrees
                    .iter()
                    .filter(|(id, _)| id == &repository.id)
                    .map(|(_, path)| path),
            ) {
                if !visited.insert(path.clone()) {
                    continue;
                }
                roots.push_back(SourceRoot {
                    path: path.clone(),
                    git: Some(repository.root.clone()),
                    checkout: None,
                    repository_id: Some(repository.id.clone()),
                    repository_name: Some(repository.name.clone()),
                    kind: None,
                    group_id: None,
                    group_name: None,
                    worktree: path != &repository.root,
                });
            }
        }
        for root in context.roots.iter().filter(|r| {
            context
                .scan_root
                .as_ref()
                .is_none_or(|s| s.root_id == r.root.root_id)
        }) {
            if context
                .scan_repository_id
                .as_ref()
                .is_some_and(|id| root.root.repository_id.as_ref() != Some(id))
            {
                continue;
            }
            roots.push_back(SourceRoot {
                path: root.path.clone(),
                git: None,
                checkout: None,
                repository_id: root.root.repository_id.clone(),
                repository_name: context
                    .repositories
                    .iter()
                    .find(|p| Some(&p.id) == root.root.repository_id.as_ref())
                    .map(|p| p.name.clone()),
                kind: Some(root.root.kind),
                group_id: Some(root.root.root_id.clone()),
                group_name: Some(root.root.label.clone()),
                worktree: false,
            });
        }
        let unchecked = if context
            .scan_pass
            .as_ref()
            .is_some_and(|pass| pass.number > 1)
            && context.scan_root.is_none()
        {
            std::mem::take(&mut roots)
        } else {
            VecDeque::new()
        };
        Self {
            oldest_source_at_ms: None,
            roots,
            unchecked,
            deferred: BTreeMap::new(),
            current: None,
            pending: None,
            capture: None,
            measurements: Default::default(),
            resume: None,
            recapture: false,
            traced_dependencies: None,
            had_gap: false,
        }
    }

    fn note_source_age(&mut self, observed: u64) {
        self.oldest_source_at_ms = Some(self.oldest_source_at_ms.unwrap_or(observed).min(observed));
    }

    fn gap(&mut self, out: &mut Discovery, message: &str) {
        self.had_gap = true;
        if let Some(capture) = self.capture.as_mut() {
            let gaps = capture.coverage.gaps();
            if !gaps.iter().any(|old| old == message) {
                gaps.push(message.into());
            }
        }
        if !out.coverage_gaps.iter().any(|old| old == message) {
            out.coverage_gaps.push(message.into());
        }
    }

    fn flush(
        &mut self,
        backend: &HostBackend,
        context: &Context,
        out: &mut Discovery,
    ) -> Result<(), ProtocolError> {
        if let Some(pass) = &context.scan_pass
            && (!out.records.is_empty()
                || !out.tracked_source_directories.is_empty()
                || self
                    .capture
                    .as_ref()
                    .is_some_and(|c| !c.directories.is_empty()))
        {
            if let Some(capture) = self.capture.as_mut() {
                capture.save(pass, backend, out, &self.measurements)?;
            } else {
                pass.save(
                    &backend.database,
                    None,
                    &out.records,
                    &out.tracked_source_directories,
                    &self.measurements,
                )?;
            }
            self.measurements.clear();
            out.records.clear();
            out.tracked_source_directories.clear();
        }
        Ok(())
    }

    fn prepare(&mut self, candidate: Candidate, out: &mut Discovery, observed_at_ms: u64) {
        match fs::MeasurementCursor::new(&candidate.path) {
            Ok(measurement) => self.pending = Some((candidate, measurement, observed_at_ms)),
            Err(_) => self.gap(out, "source_discovery_incomplete"),
        }
    }

    fn step(
        &mut self,
        backend: &HostBackend,
        context: &mut Context,
        out: &mut Discovery,
        budget: DiscoveryBudget,
    ) -> Result<bool, ProtocolError> {
        let started = Instant::now();
        let mut entries = 0;
        loop {
            if context.scan_pass.is_some()
                && (out.records.len() >= crate::storage::scan_pages::PAGE
                    || self
                        .capture
                        .as_ref()
                        .is_some_and(Capture::directory_batch_full)
                    || out.tracked_source_directories.len() >= crate::storage::scan_pages::PAGE)
            {
                self.flush(backend, context, out)?;
                return Ok(false);
            }
            if let Some(resume) = self.resume.as_mut() {
                match resume.step(backend, context, budget)? {
                    ResumeStep::Continue => {}
                    ResumeStep::Done(observed) => {
                        self.note_source_age(observed);
                        self.resume = None;
                    }
                    ResumeStep::Recapture(root) => {
                        self.resume = None;
                        self.roots.push_front(*root);
                        self.recapture = true;
                    }
                }
                return Ok(false);
            }
            if entries >= budget.entries.max(1)
                || (entries > 0 && started.elapsed() >= budget.elapsed)
            {
                return Ok(false);
            }
            if let Some((candidate, measurement, observed_at_ms)) = self.pending.as_mut() {
                let measured = measurement.step(
                    budget.entries.saturating_sub(entries).max(1),
                    budget.elapsed.saturating_sub(started.elapsed()),
                );
                match measured {
                    Ok(None) => return Ok(false),
                    Ok(Some(measured)) => {
                        // Only ordinary flat, registered directories can reuse a
                        // half-finished pass. Rewalk and hash every filesystem
                        // measurement and keep the original verification time.
                        // Git source and verified recovery records are freshly
                        // observed when an interrupted root is replayed.
                        let stamp = if let (Some(pass), Some(root)) =
                            (&context.scan_pass, &self.capture)
                            && matches!(
                                candidate.kind,
                                api::Kind::BuildOutput
                                    | api::Kind::DependencyCache
                                    | api::Kind::Unknown
                            )
                            && candidate.root.git.is_none()
                        {
                            let stamp = crate::storage::hash(
                                crate::storage::json(&(
                                    &candidate.path,
                                    &measured,
                                    // The public measurement omits private inode evidence.
                                    &measured.directory_baseline,
                                    candidate.kind,
                                    candidate.recognized,
                                ))?
                                .as_bytes(),
                            );
                            if pass.resume_measurement(
                                &backend.database,
                                &root.key,
                                &stamp,
                                context.now_ms,
                            )? {
                                self.pending = None;
                                return Ok(false);
                            }
                            Some(stamp)
                        } else {
                            None
                        };
                        context
                            .discovery_measurements
                            .insert(candidate.path.clone(), measured);
                        let result = backend.directory_candidate(
                            &candidate.path,
                            &candidate.root.path,
                            candidate.root.git.as_deref(),
                            candidate.kind,
                            candidate.recognized,
                            context,
                        );
                        context.discovery_measurements.remove(&candidate.path);
                        match result {
                            Ok(record)
                                if candidate.next_output.is_some()
                                    && candidate.next_output != record.next_output_baseline =>
                            {
                                self.gap(out, "next_build_inputs_changed");
                            }
                            Ok(mut record) => {
                                record.artifact.verified_at_ms = record
                                    .artifact
                                    .verified_at_ms
                                    .map(|at| at.min(*observed_at_ms));
                                record.artifact.repository_id =
                                    candidate.root.repository_id.clone();
                                record.artifact.repository_name =
                                    candidate.root.repository_name.clone();
                                record.artifact.group_id = candidate.root.group_id.clone();
                                record.artifact.group_name = candidate.root.group_name.clone();
                                if let Some(owner) = &candidate.root.checkout {
                                    // Even a tracked item has a known owner. Do not
                                    // let a failed index check turn the next scan
                                    // into a legacy observation with no binding.
                                    record.configured_checkout = Some(owner.proof.clone());
                                    if let Err(error) = owner.check(&record, context) {
                                        record.blockers.push(error.message);
                                    }
                                }
                                if record.artifact.kind == api::Kind::Backup
                                    && backend.observe_backup(&mut record, context).is_err()
                                {
                                    self.gap(out, "backup_observation_incomplete");
                                }
                                if context.scan_pass.is_some() {
                                    finalize_ancestors(&mut record);
                                }
                                if let Some(stamp) = stamp {
                                    self.measurements
                                        .insert(record.artifact.artifact_id.clone(), stamp);
                                }
                                out.records.push(record);
                            }
                            Err(_) => {
                                self.gap(out, "source_discovery_incomplete");
                            }
                        }
                    }
                    Err(_) => {
                        self.gap(out, "source_measurement_incomplete");
                    }
                }
                self.pending = None;
                // A candidate includes bounded native Git/process checks. It is
                // the last operation in this turn even when enumeration is cheap.
                return Ok(false);
            }
            if let Some(child) = self.traced_dependencies.take() {
                self.prepare(child, out, context.now_ms);
                continue;
            }
            if self.current.is_none() {
                if self.roots.is_empty() && !self.unchecked.is_empty() {
                    self.schedule_sources(backend, context)?;
                    return Ok(false);
                }
                let Some(mut root) = self
                    .roots
                    .pop_front()
                    .or_else(|| self.deferred.pop_first().map(|(_, root)| root))
                else {
                    if !self.had_gap {
                        out.complete_kinds.extend([
                            api::Kind::BuildOutput,
                            api::Kind::DependencyCache,
                            api::Kind::Worktree,
                            api::Kind::Backup,
                            api::Kind::Unknown,
                        ]);
                    }
                    return Ok(true);
                };
                entries += 1;
                if root.git.is_some() && fs::identity(&root.path).is_err() {
                    self.recapture = false;
                    self.gap(out, "source_discovery_unavailable");
                    continue;
                }
                if let Some(configured) = context
                    .roots
                    .iter()
                    .find(|r| Some(&r.root.root_id) == root.group_id.as_ref())
                {
                    if fs::identity(&root.path).ok() != Some((configured.device, configured.inode))
                    {
                        self.gap(out, "configured_root_identity_changed");
                        continue;
                    }
                    root.checkout = match backend.configured_owner(configured, context) {
                        Ok(owner) => owner,
                        Err(error) => {
                            self.gap(out, &error.message);
                            continue;
                        }
                    };
                }
                if let Ok(filesystem) = fs::filesystem(
                    &root.path,
                    context.now_ms,
                    root.group_name.as_deref().unwrap_or("Project storage"),
                ) && !out
                    .filesystems
                    .iter()
                    .any(|old| old.filesystem_id == filesystem.filesystem_id)
                {
                    out.filesystems.push(filesystem);
                }
                if root.git.is_some()
                    && root
                        .repository_id
                        .as_ref()
                        .is_some_and(|id| context.git_worktree_gaps.contains(id))
                {
                    self.gap(out, "worktree_discovery_incomplete");
                }
                if let Err(error) = self.begin_root(backend, context, &root) {
                    self.roots.push_front(root);
                    return Err(error);
                }
                if self.resume.is_some() {
                    return Ok(false);
                }
                let directory = match std::fs::read_dir(&root.path) {
                    Ok(directory) => directory,
                    Err(_) => {
                        self.capture = None;
                        self.gap(out, "source_discovery_unavailable");
                        continue;
                    }
                };
                let worktree = root.worktree;
                self.current = Some((root.clone(), vec![(root.path.clone(), directory, 0)]));
                if worktree {
                    self.prepare(
                        Candidate {
                            path: root.path.clone(),
                            root,
                            kind: api::Kind::Worktree,
                            recognized: true,
                            next_output: None,
                        },
                        out,
                        context.now_ms,
                    );
                }
                continue;
            }
            let (root, parent, depth, entry) = {
                let (root, stack) = self.current.as_mut().expect("selected source root");
                let Some((parent, directory, depth)) = stack.last_mut() else {
                    let root = root.clone();
                    self.flush(backend, context, out)?;
                    self.seal_root(backend, context, &root, out)?;
                    self.current = None;
                    return Ok(false);
                };
                let Some(entry) = directory.next() else {
                    stack.pop();
                    continue;
                };
                (root.clone(), parent.clone(), *depth, entry)
            };
            entries += 1;
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    self.gap(out, "source_discovery_incomplete");
                    continue;
                }
            };
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let entry_path = entry.path();
            if let Some(selected) = context.scan_root.as_ref() {
                let encloses = |path: &std::path::Path| path.starts_with(&entry_path);
                let nested_registration = context
                    .roots
                    .iter()
                    .any(|r| r.root.root_id != selected.root_id && encloses(&r.path))
                    || context.repositories.iter().any(|r| encloses(&r.root))
                    || context.worktrees.iter().any(|(_, p)| encloses(p));
                if nested_registration {
                    self.gap(out, "nested_registered_source");
                    continue;
                }
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if root.kind.is_none()
                && matches!(
                    name.as_ref(),
                    ".git"
                        | ".devcoordinator"
                        | ".devcoordinator-test"
                        | ".ssh"
                        | "sessions"
                        | "archived_sessions"
                )
            {
                continue;
            }
            let mut discovery_gap = false;
            let next_output = (root.kind.is_none()
                && name != ".next"
                && super::next_output::has_manifest(&entry_path))
            .then(|| super::next_output::baseline(&entry_path, &root.path, context).ok())
            .flatten();
            let selected = if let Some(proof) = &next_output {
                // Older inventories already contain this traced child. Keep its ID
                // and normal protection checks when the parent becomes discoverable.
                let child = entry_path.join("standalone/node_modules");
                if fs::open_directory(&child).is_ok() {
                    self.traced_dependencies = Some(Candidate {
                        root: root.clone(),
                        path: child,
                        kind: api::Kind::DependencyCache,
                        recognized: true,
                        next_output: Some(proof.clone()),
                    });
                }
                Some((api::Kind::BuildOutput, true))
            } else if let Some(kind) = root.kind {
                Some((kind, kind != api::Kind::Unknown))
            } else {
                match name.as_ref() {
                    "target" => Some((
                        api::Kind::BuildOutput,
                        parent.join("Cargo.toml").is_file()
                            && entry_path.join(".rustc_info.json").is_file(),
                    )),
                    "node_modules" => Some((
                        api::Kind::DependencyCache,
                        parent.join("package.json").is_file()
                            && (entry_path.join(".package-lock.json").is_file()
                                || entry_path.join(".modules.yaml").is_file()),
                    )),
                    ".venv" | ".venv-v3" | "venv" => Some((
                        api::Kind::DependencyCache,
                        entry_path.join("pyvenv.cfg").is_file(),
                    )),
                    ".pytest_cache" | ".ruff_cache" => Some((
                        api::Kind::DependencyCache,
                        entry_path.join("CACHEDIR.TAG").is_file(),
                    )),
                    "dist" | "build" | "bazel-out" | ".next" => {
                        let tracked_source =
                            match tracked_source_directory(&root, &entry_path, context) {
                                Ok(tracked) => Some(tracked),
                                Err(_) => {
                                    discovery_gap = true;
                                    None
                                }
                            };
                        if tracked_source == Some(true) {
                            out.tracked_source_directories.insert(entry_path.clone());
                        }
                        classify_unconfigured_directory(name.as_ref(), tracked_source)
                    }
                    _ => None,
                }
            };
            if discovery_gap {
                self.gap(out, "source_discovery_incomplete");
            }
            if let Some((kind, recognized)) = selected {
                let mut selected_root = root.clone();
                if selected_root.git.is_none() {
                    selected_root.git = context
                        .repositories
                        .iter()
                        .find(|repository| entry_path.starts_with(&repository.root))
                        .map(|repository| repository.root.clone());
                }
                self.prepare(
                    Candidate {
                        root: selected_root,
                        path: entry_path,
                        kind,
                        recognized,
                        next_output,
                    },
                    out,
                    context.now_ms,
                );
                continue;
            }
            if depth >= 8 || entry_path.join(".git").exists() {
                continue;
            }
            let child_depth = depth + 1;
            match std::fs::read_dir(&entry_path) {
                Ok(directory) => {
                    if let Some(capture) = self.capture.as_mut() {
                        capture.note_directory(&entry_path);
                    }
                    let (_, stack) = self.current.as_mut().expect("selected source root");
                    stack.push((entry_path, directory, child_depth));
                }
                Err(_) => {
                    self.gap(out, "source_discovery_incomplete");
                }
            }
        }
    }
}

fn finalize_ancestors(record: &mut crate::storage::model::Record) {
    let mut ancestors = BTreeSet::new();
    for alias in &record.private_aliases {
        for parent in alias
            .ancestors()
            .skip(usize::from(record.artifact.kind != api::Kind::Evidence))
        {
            if let Ok((device, inode)) = fs::identity(parent) {
                ancestors.insert(format!("fs:{device}:{inode}"));
            }
        }
    }
    record.ancestor_keys = ancestors.into_iter().collect();
}

impl HostBackend {
    pub(super) fn discover_host_step(
        &self,
        context: &Context,
        cursor: &mut DiscoveryCursor,
        budget: DiscoveryBudget,
    ) -> Result<Option<Discovery>, ProtocolError> {
        if cursor.complete {
            return Err(unavailable("discovery_already_complete"));
        }
        let state = cursor.host.get_or_insert_with(|| {
            let mut context = context.clone();
            context.discovering = true;
            HostScan {
                sources: SourceCursor::new(&context),
                result: Discovery {
                    scan_root: context.scan_root.clone(),
                    repository_id: context.scan_repository_id.clone(),
                    ..Discovery::default()
                },
                context,
                phase: 0,
                evidence: super::evidence::EvidenceCursor::default(),
                finalize_index: 0,
            }
        });
        state.context.now_ms = context.now_ms;
        // A shared dependency observation can expire during a large scan.
        // Replace it between checkouts. Never update earlier page timestamps
        // or mix consumer snapshots within a pending measurement.
        if state.phase == 1
            && state.sources.current.is_none()
            && state.sources.resume.is_none()
            && state.context.docker_snapshot_at_ms.is_some_and(|at| {
                at > context.now_ms
                    || context.now_ms.saturating_sub(at) > crate::storage::OBSERVATION_FRESH_MS
            })
        {
            state.context.docker_snapshot = None;
            state.context.docker_snapshot_at_ms = None;
            state.phase = 0;
        }
        match state.phase {
            0 => {
                match self.container_rows() {
                    Ok(rows) => {
                        state.context.docker_snapshot = Some(std::sync::Arc::new(rows));
                        state.context.docker_snapshot_at_ms = Some(context.now_ms);
                        state.context.docker_unavailable = false;
                    }
                    Err(error) => {
                        state.context.docker_unavailable = true;
                        let category = match error.message.as_str() {
                            "docker_unavailable" => "invocation_failed",
                            "docker_observation_incomplete" => "command_or_output_incomplete",
                            "docker_metadata_invalid" => "metadata_invalid",
                            "docker_inventory_limit" => "inventory_limit",
                            _ => "other",
                        };
                        tracing::error!(
                            failure_category = category,
                            "native Docker container snapshot failed"
                        );
                    }
                };
                state.phase = 1;
            }
            1 => {
                if state
                    .sources
                    .step(self, &mut state.context, &mut state.result, budget)?
                {
                    state.phase = if state.context.scan_root.is_some() {
                        5
                    } else {
                        2
                    };
                }
            }
            2 => {
                if self.discover_evidence_step(
                    &state.context,
                    &mut state.result,
                    &mut state.evidence,
                    budget,
                )? {
                    state.phase = 3;
                }
            }
            3 => {
                if !state.context.repositories.is_empty() {
                    match self.discover_docker(&state.context, &mut state.result) {
                        Ok(()) => state.result.complete_kinds.extend([
                            api::Kind::Container,
                            api::Kind::Image,
                            api::Kind::Network,
                            api::Kind::Volume,
                            api::Kind::Mount,
                            api::Kind::BackingDirectory,
                        ]),
                        Err(_) => state
                            .result
                            .coverage_gaps
                            .push("docker_discovery_incomplete".into()),
                    }
                };
                state.phase = 4;
            }
            4 => {
                self.discover_retained_backing(&state.context, &mut state.result)?;
                state.phase = 5;
            }
            _ => {
                let started = Instant::now();
                let mut processed = 0;
                for record in state.result.records.iter_mut().skip(state.finalize_index) {
                    if processed >= 32 || (processed > 0 && started.elapsed() >= budget.elapsed) {
                        break;
                    }
                    finalize_ancestors(record);
                    processed += 1;
                }
                state.finalize_index += processed;
                if state.finalize_index >= state.result.records.len() {
                    let mut filesystems = BTreeSet::new();
                    state
                        .result
                        .filesystems
                        .retain(|f| filesystems.insert(f.filesystem_id.clone()));
                    cursor.complete = true;
                    return Ok(Some(std::mem::take(&mut state.result)));
                }
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation_test_support::Fixture;
    use crate::storage::model::Repository;
    use std::process::Command;

    fn git(path: &std::path::Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .current_dir(path)
                .args(args)
                .status()
                .expect("git available")
                .success(),
            "git {:?}",
            args
        );
    }

    #[test]
    fn configured_source_scan_continues_past_ten_thousand_candidates() {
        // The default /tmp/<name> is a protected root. Use a real child
        // directory without relying on a host-specific nested TMPDIR.
        let parent = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir_in(parent.path()).unwrap();
        let count = 10_003;
        for i in 0..count {
            let directory = root.path().join(i.to_string());
            std::fs::create_dir(&directory).unwrap();
            std::fs::write(directory.join("output"), b"before").unwrap();
        }
        let (device, inode) = fs::identity(root.path()).unwrap();
        let mut context = Context {
            roots: vec![crate::storage::model::RootRecord {
                root: api::Root {
                    root_id: "bounded-fixture".into(),
                    repository_id: None,
                    label: "large fixture".into(),
                    kind: api::Kind::Unknown,
                    revision: 1,
                },
                path: root.path().into(),
                device,
                inode,
            }],
            discovering: true,
            docker_snapshot: Some(std::sync::Arc::new(vec![])),
            ..Context::default()
        };
        let fixture = Fixture::new();
        let backend = HostBackend::new(fixture.config.clone(), fixture.database.clone());
        let service = crate::storage::read_tests::service(&fixture);
        let caller = crate::storage::worker::system_caller();
        let declared = service
            .set_root(
                api::RootSet {
                    root_id: Some("bounded-fixture".into()),
                    repository_id: None,
                    expected_revision: 0,
                    label: "large fixture".into(),
                    path: root.path().to_str().unwrap().into(),
                    kind: api::Kind::Unknown,
                },
                &caller,
            )
            .unwrap();
        let selection = api::ScanRoot {
            root_id: declared.root_id,
            expected_revision: declared.revision,
        };
        context.scan_root = Some(selection.clone());
        context.now_ms = 1000;
        let peer = crate::storage::read_tests::record("unrelated-existing", 1000);
        crate::storage::read_tests::save(&service, &peer);
        let peer_before =
            crate::storage::json(&service.record("unrelated-existing").unwrap()).unwrap();
        let receipt = service
            .scan(
                api::Scan {
                    root: Some(selection.clone()),
                    repository_id: None,
                    idempotency_key: "over-ten-thousand".into(),
                },
                &crate::storage::worker::system_caller(),
            )
            .unwrap();
        let pass = crate::storage::scan_pages::ScanPass::open(&service, &receipt.job_id).unwrap();
        let budget = DiscoveryBudget {
            entries: 16,
            elapsed: Duration::from_millis(25),
        };
        let mut result = Discovery {
            scan_root: Some(selection),
            ..Discovery::default()
        };
        context.scan_pass = Some(pass.clone());
        let mut source = SourceCursor::new(&context);
        for _ in 0..80 {
            assert!(
                !source
                    .step(&backend, &mut context, &mut result, budget)
                    .unwrap()
            );
        }
        let prior=service.database.read(|c|{
            let mut query=c.prepare("SELECT record_json#>>'{locator,path}' FROM storage_scan_pages WHERE job_id=$1 ORDER BY artifact_id LIMIT 3")?;
            Ok(query.query_map([&receipt.job_id],|r|r.get::<_,String>(0))?.collect::<Result<Vec<_>,_>>()?)
        }).unwrap();
        assert_eq!(prior.len(), 3);
        // The first directory gains a child. In the second, only the private
        // inode evidence distinguishes a rewrite with the same size and mtime.
        // Leave the third unchanged so valid partial work must still resume.
        std::fs::write(PathBuf::from(&prior[0]).join("changed"), b"after restart").unwrap();
        let hidden = PathBuf::from(&prior[1]);
        let file = hidden.join("output");
        let before = fs::measure(&hidden).unwrap();
        let original = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::fs::write(&file, b"edited").unwrap();
        std::fs::File::open(&file)
            .unwrap()
            .set_modified(original)
            .unwrap();
        let rewritten = fs::measure(&hidden).unwrap();
        assert_eq!(before.entries, rewritten.entries);
        assert_eq!(before.bytes, rewritten.bytes);
        assert_eq!(before.newest_modified_ns, rewritten.newest_modified_ns);
        assert_ne!(before.directory_baseline, rewritten.directory_baseline);
        context.now_ms = 2000;
        context.scan_pass =
            Some(crate::storage::scan_pages::ScanPass::open(&service, &receipt.job_id).unwrap());
        source = SourceCursor::new(&context);
        result.records.clear();
        let mut slices = 0;
        while !source
            .step(&backend, &mut context, &mut result, budget)
            .unwrap()
        {
            assert!(result.records.len() <= crate::storage::scan_pages::PAGE);
            slices += 1;
            assert!(slices < 3 * count + 10);
        }
        assert!(slices > count && result.coverage_gaps.is_empty());
        assert!(result.records.is_empty());
        // A restart after a full root checkpoint reopens the same durable job,
        // including a second restart partway through reattaching those pages.
        for interrupted in [true, false] {
            let resumed =
                crate::storage::scan_pages::ScanPass::open(&service, &receipt.job_id).unwrap();
            assert_eq!(resumed.sequence, pass.sequence);
            context.scan_pass = Some(resumed);
            source = SourceCursor::new(&context);
            let mut turns = 0;
            loop {
                turns += 1;
                if source
                    .step(&backend, &mut context, &mut result, budget)
                    .unwrap()
                {
                    break;
                }
                assert!(turns < count / 16);
                if interrupted && turns == 4 {
                    break;
                }
            }
        }
        let resumed = context.scan_pass.unwrap();
        let mut after = String::new();
        let mut observed = 0;
        loop {
            let rows = resumed.page(&service.database, &after).unwrap();
            assert!(rows.len() <= crate::storage::scan_pages::PAGE);
            let Some(last) = rows.last() else {
                break;
            };
            assert!(last.artifact.artifact_id > after);
            after = last.artifact.artifact_id.clone();
            observed += rows.len();
        }
        assert_eq!(observed, count);
        for (i, path) in prior.iter().enumerate() {
            let at:i64=service.database.read(|c|Ok(c.query_row("SELECT (record_json#>>'{artifact,verified_at_ms}')::bigint FROM storage_scan_pages WHERE job_id=$1 AND record_json#>>'{locator,path}'=$2",crate::database::params![receipt.job_id,path],|r|r.get(0))?)).unwrap();
            assert_eq!(
                at,
                if i < 2 { 2000 } else { 1000 },
                "wrong observation reused at slot {i}"
            );
        }
        let mut reconciliation =
            crate::storage::reconcile::ReconcileCursor::new(&service, result, pass.sequence)
                .unwrap();
        reconciliation.use_pages(resumed, source.oldest_source_at_ms);
        let mut turns = 0;
        loop {
            let (done, rows, _) = reconciliation.step(&service, budget.elapsed).unwrap();
            assert!(rows <= 32);
            turns += 1;
            if done {
                break;
            }
            assert!(turns < count * 3);
        }
        let published: i64=service.database.read(|c|Ok(c.query_row("SELECT count(*) FROM storage_artifacts WHERE record_json#>>'{artifact,group_id}'='bounded-fixture'",[],|r|r.get(0))?)).unwrap();
        assert_eq!(published, count as i64);
        assert_eq!(
            crate::storage::json(&service.record("unrelated-existing").unwrap()).unwrap(),
            peer_before
        );
        // The worker normally retires these pages after its terminal receipt.
        // This direct reconciliation fixture drives the same bounded cleanup.
        let mut reclaimed = 0;
        while !crate::storage::scan_pages::discard(&service.database, &receipt.job_id).unwrap() {
            reclaimed += 1;
            assert!(reclaimed < count / 16);
        }
        assert!(reclaimed >= count / crate::storage::scan_pages::PAGE);
        assert!(
            service
                .database
                .read(|c| Ok(c.query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM storage_scan_passes WHERE job_id=$1)",
                    [&receipt.job_id],
                    |r| r.get::<_, bool>(0)
                )?))
                .unwrap()
        );
    }

    #[test]
    fn tracked_build_named_directory_stays_source() {
        let temporary = tempfile::tempdir().unwrap();
        let repository = temporary.path().join("repo");
        std::fs::create_dir_all(repository.join("build")).unwrap();
        std::fs::write(repository.join("build/source.txt"), "tracked source\n").unwrap();
        git(&repository, &["init", "--quiet", "--initial-branch=main"]);
        git(&repository, &["add", "build/source.txt"]);
        git(
            &repository,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "tracked build directory",
            ],
        );

        let context = Context {
            repositories: vec![Repository {
                id: "fixture".into(),
                name: "Fixture".into(),
                root: repository.clone(),
                execution_uid: unsafe { libc::geteuid() },
            }],
            ..Context::default()
        };
        let root = SourceRoot {
            path: repository.clone(),
            git: Some(repository.clone()),
            checkout: None,
            repository_id: Some("fixture".into()),
            repository_name: Some("Fixture".into()),
            kind: None,
            group_id: None,
            group_name: None,
            worktree: false,
        };

        assert!(tracked_source_directory(&root, &repository.join("build"), &context,).unwrap());
        let linked = temporary.path().join("linked");
        git(
            &repository,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                linked.to_str().unwrap(),
                "HEAD",
            ],
        );
        let linked_context = Context {
            worktrees: vec![("fixture".into(), linked.clone())],
            ..context.clone()
        };
        let linked_root = SourceRoot {
            path: linked.clone(),
            git: Some(repository.clone()),
            checkout: None,
            repository_id: Some("fixture".into()),
            repository_name: Some("Fixture".into()),
            kind: None,
            group_id: None,
            group_name: None,
            worktree: true,
        };
        assert!(
            tracked_source_directory(&linked_root, &linked.join("build"), &linked_context,)
                .unwrap()
        );
        assert_eq!(classify_unconfigured_directory("build", Some(true)), None);
        assert_eq!(
            classify_unconfigured_directory("build", Some(false)),
            Some((api::Kind::BuildOutput, false))
        );
        assert_eq!(classify_unconfigured_directory("build", None), None);

        let fixture = Fixture::new();
        let backend = HostBackend::new(fixture.config.clone(), fixture.database.clone());
        let mut scan_context = context;
        scan_context.discovering = true;
        let mut cursor = SourceCursor::new(&scan_context);
        let mut discovery = Discovery::default();
        for _ in 0..64 {
            if cursor
                .step(
                    &backend,
                    &mut scan_context,
                    &mut discovery,
                    DiscoveryBudget {
                        entries: 256,
                        elapsed: Duration::from_millis(100),
                    },
                )
                .unwrap()
            {
                break;
            }
        }
        assert!(
            discovery
                .tracked_source_directories
                .contains(&repository.join("build"))
        );
        assert!(discovery.records.iter().all(|record| {
            !matches!(
                &record.locator,
                crate::storage::model::Locator::Directory { path, .. }
                    if path == &repository.join("build")
            )
        }));

        let generated = repository.join("dist");
        std::fs::create_dir(&generated).unwrap();
        std::fs::write(generated.join("output.bin"), "generated output").unwrap();
        for cached_at in [1_000, 900] {
            scan_context.now_ms = 1_000;
            scan_context.docker_snapshot = Some(std::sync::Arc::new(Vec::new()));
            scan_context.docker_snapshot_at_ms = Some(cached_at);
            let mut cursor = SourceCursor::new(&scan_context);
            let mut discovery = Discovery::default();
            let budget = DiscoveryBudget {
                entries: 1,
                elapsed: Duration::from_millis(100),
            };
            for _ in 0..64 {
                assert!(
                    !cursor
                        .step(&backend, &mut scan_context, &mut discovery, budget)
                        .unwrap()
                );
                if cursor.pending.is_some() {
                    break;
                }
            }
            assert!(cursor.pending.is_some());
            scan_context.now_ms += crate::storage::OBSERVATION_FRESH_MS + 1;
            if cached_at == 1_000 {
                // A later dependency observation cannot refresh measurement
                // metadata already acquired before this long continuation.
                scan_context.docker_snapshot_at_ms = Some(scan_context.now_ms);
            }
            for _ in 0..64 {
                if cursor
                    .step(&backend, &mut scan_context, &mut discovery, budget)
                    .unwrap()
                {
                    break;
                }
            }
            let record = discovery
                .records
                .iter()
                .find(|record| {
                    matches!(
                        &record.locator,
                        crate::storage::model::Locator::Directory { path, .. } if path == &generated
                    )
                })
                .unwrap();
            assert_eq!(record.artifact.verified_at_ms, Some(cached_at));
            assert!(generated.is_dir());
        }
        configured_owners(&fixture, &backend, &repository, &linked);
    }

    fn configured_owners(
        fixture: &Fixture,
        backend: &HostBackend,
        main: &std::path::Path,
        linked: &std::path::Path,
    ) {
        use crate::{repository::Registry, storage::model::RootRecord};
        let registry = Registry::new(fixture.database.clone());
        let uid = rustix::process::getuid().as_raw();
        let gid = rustix::process::getgid().as_raw();
        let primary = registry.register(main, uid, gid).unwrap();
        let copy = registry.register(linked, uid, gid).unwrap();
        let nested = linked.join("enclosed");
        git(
            main,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                nested.to_str().unwrap(),
                "HEAD",
            ],
        );
        let inner = registry.register(&nested, uid, gid).unwrap();
        assert_ne!(inner.worktree_id, copy.worktree_id);
        let mut context = crate::storage::read_tests::service(fixture)
            .context()
            .unwrap();
        context.discovering = true;
        context.docker_snapshot = Some(std::sync::Arc::new(Vec::new()));
        for checkout in [main, nested.as_path(), linked] {
            let (device, inode) = fs::identity(checkout).unwrap();
            let scope = RootRecord {
                path: checkout.to_owned(),
                device,
                inode,
                root: api::Root {
                    root_id: "configured".into(),
                    kind: api::Kind::BuildOutput,
                    repository_id: Some(primary.repository_id.clone()),
                    revision: 1,
                    label: "Fixture".into(),
                },
            };
            context.roots = vec![scope.clone()];
            let owner = backend.configured_owner(&scope, &context).unwrap().unwrap();
            let observed = |name: &str| {
                let mut record = backend
                    .directory_candidate(
                        &checkout.join(name),
                        checkout,
                        None,
                        api::Kind::BuildOutput,
                        true,
                        &context,
                    )
                    .unwrap();
                record.artifact.group_id = Some(scope.root.root_id.clone());
                record.artifact.repository_id = Some(primary.repository_id.clone());
                record
            };
            assert_eq!(
                owner
                    .check(&observed("build"), &context)
                    .unwrap_err()
                    .message,
                "tracked_source"
            );
            let output = checkout.join("dist");
            std::fs::create_dir_all(&output).unwrap();
            let mut safe = observed("dist");
            let proof = backend.configured_proof(&safe, &context).unwrap().unwrap();
            safe.configured_checkout = Some(proof.clone());
            assert_eq!(
                backend.configured_proof(&safe, &context).unwrap(),
                Some(proof)
            );
            if checkout == nested {
                // An outer index can track this exact file independently of
                // the closer linked checkout. Both must agree it is disposable.
                std::fs::write(output.join("data"), b"fixture data").unwrap();
                git(
                    linked,
                    &["update-index", "--add", "--", "enclosed/dist/data"],
                );
                assert_eq!(
                    backend
                        .configured_proof(&safe, &context)
                        .err()
                        .map(|e| e.message),
                    Some("tracked_source".into()),
                    "the outer checkout tracks this file"
                );
                git(
                    linked,
                    &["update-index", "--force-remove", "--", "enclosed/dist/data"],
                );
            }
            let mut conflicting = context.clone();
            conflicting
                .worktrees
                .push(("other".into(), checkout.to_owned()));
            assert_eq!(
                backend
                    .configured_proof(&safe, &conflicting)
                    .unwrap_err()
                    .message,
                "git_owner_unknown"
            );
            let mut stale = context.clone();
            stale.registered_worktrees.insert(
                (primary.repository_id.clone(), checkout.to_owned()),
                "wrong".into(),
            );
            assert_eq!(
                backend.configured_proof(&safe, &stale).unwrap_err().message,
                "worktree_membership_changed"
            );
            safe.private_aliases.push(checkout.join("build"));
            assert_eq!(
                backend
                    .configured_proof(&safe, &context)
                    .unwrap_err()
                    .message,
                "external_alias"
            );
        }
        assert_ne!(primary.worktree_id, copy.worktree_id);
        // A stale registration and an old, still-listed Git entry are
        // insufficient when another repository replaces the checkout.
        let scope = context.roots[0].clone();
        let saved = linked.with_file_name("original-linked");
        std::fs::rename(linked, &saved).unwrap();
        std::fs::create_dir(linked).unwrap();
        git(linked, &["init", "--quiet", "--initial-branch=main"]);
        let (device, inode) = fs::identity(linked).unwrap();
        let swapped = RootRecord {
            device,
            inode,
            ..scope
        };
        assert!(backend.configured_owner(&swapped, &context).is_err());
    }
}
