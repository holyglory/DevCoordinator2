//! Root-local scan receipts. A receipt is evidence of a past observation,
//! never a fresh verification, cleanup approval or substitute for live guards.
use super::{Context, Discovery, DiscoveryBudget, HostBackend, SourceCursor, SourceRoot, fs};
use crate::storage::{
    OBSERVATION_FRESH_MS, hash, json,
    model::{Locator, Record},
    native::{WORKTREE_LIST_OUTPUT_LIMIT, git_bytes_with_stderr_limit},
    scan_pages::{Coverage, DIRECTORY_PAGE, PAGE, ScanPass, SourcePriority},
};
use devcoordinator2_api::{ProtocolError, storage as api};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub(super) struct Capture {
    pub key: String,
    pub coverage: Coverage,
    pub directories: BTreeMap<PathBuf, String>,
    directory_bytes: usize,
    observed: u64,
}

fn stamp(m: &std::fs::Metadata) -> String {
    let fields = (
        m.dev(),
        m.ino(),
        m.uid(),
        m.gid(),
        m.mode(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    );
    hash(json(&fields).expect("integer metadata").as_bytes())
}

fn directory_stamp(path: &Path) -> Option<String> {
    let stat = fs::open_directory(path).ok()?.metadata().ok()?;
    Some(stamp(&stat))
}

impl SourceRoot {
    // Stable per route, independent of the current enumeration order. The
    // mutable witness is checked separately, including before sealing a root.
    fn source_key(&self) -> Option<String> {
        let route = json(&(
            &self.repository_id,
            self.git.as_ref()?,
            &self.path,
            self.worktree,
        ))
        .ok()?;
        Some(format!("source/v1/{}", hash(route.as_bytes())))
    }

    fn witness(&self, context: &Context) -> Option<String> {
        let id = self.repository_id.as_ref()?;
        let main = self.git.as_ref()?;
        let key = (id.clone(), self.path.clone());
        let registration = context
            .repositories
            .iter()
            .find(|r| r.id == *id && r.root == *main)?;
        if context.git_worktree_gaps.contains(id)
            || !context.git_worktrees.contains(&key)
            || context
                .worktrees
                .iter()
                .any(|(owner, path)| owner != id && path == &self.path)
        {
            return None;
        }
        let git = |args: &[&str]| {
            let (bytes, warning) = git_bytes_with_stderr_limit(
                &self.path,
                args,
                context,
                Some(WORKTREE_LIST_OUTPUT_LIMIT),
            )
            .ok()?;
            warning.is_empty().then_some(bytes)
        };
        let details = git(&[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
            "--git-dir",
            "--git-path",
            "index",
            "HEAD",
            "--symbolic-full-name",
            "HEAD",
        ])?;
        let fields = std::str::from_utf8(&details)
            .ok()?
            .lines()
            .collect::<Vec<_>>();
        let [checkout, common, admin, index, head, _branch] = fields.as_slice() else {
            return None;
        };
        let common = Path::new(common);
        let admin = Path::new(admin);
        if Path::new(checkout) != self.path
            || common != main.join(".git")
            || (self.worktree && admin.parent() != Some(common.join("worktrees").as_path()))
            || (!self.worktree && admin != common)
            || Path::new(index) != admin.join("index")
            || !matches!(head.len(), 40 | 64)
            || !head.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        let admin_identity = fs::identity(admin).ok()?;
        let index = std::fs::symlink_metadata(index).ok()?;
        if !index.is_file() {
            return None;
        }
        // This is a bounded change detector. An unavailable or oversized
        // response disables reuse, never ordinary native discovery.
        let status = git(&["status", "--porcelain=v1", "-z", "--untracked-files=normal"])?;
        let related = |p: &Path| p.starts_with(&self.path) || self.path.starts_with(p);
        let witness = json(&(
            registration.execution_uid,
            &registration.name,
            context.registered_worktrees.get(&key),
            fs::identity(main).ok()?,
            fs::identity(common).ok()?,
            admin_identity,
            directory_stamp(&self.path)?,
            stamp(&index),
            hash(&details),
            hash(&status),
            context
                .current_paths
                .iter()
                .filter(|p| related(p))
                .collect::<Vec<_>>(),
            context
                .active_worktrees
                .iter()
                .filter(|p| related(p))
                .collect::<Vec<_>>(),
            context
                .roots
                .iter()
                .filter(|r| related(&r.path))
                .collect::<Vec<_>>(),
        ))
        .ok()?;
        Some(hash(witness.as_bytes()))
    }

    fn capture(&self, context: &Context) -> Option<Capture> {
        let (key, coverage) = if let Some(group) = &self.group_id {
            let stat = std::fs::symlink_metadata(&self.path).ok()?;
            let revision = context
                .roots
                .iter()
                .find(|r| &r.root.root_id == group)
                .map(|r| r.root.revision);
            // Retain the registered-root format so interrupted flat scans can
            // still remeasure and recognize older job-private pages.
            let flat = json(&(
                group,
                revision,
                &self.path,
                stat.dev(),
                stat.ino(),
                stat.mtime(),
                stat.mtime_nsec(),
            ))
            .ok()?;
            // A Git index change need not touch the scoped directory. Older
            // flat checkpoints cannot supply this owner or its index check.
            let key = if let Some(owner) = &self.checkout {
                let indexes = owner
                    .indexes()
                    .map(|(index, head)| {
                        let index = std::fs::symlink_metadata(index).ok()?;
                        index.is_file().then(|| (head, stamp(&index)))
                    })
                    .collect::<Option<Vec<_>>>()?;
                hash(json(&(flat, &owner.proof, indexes)).ok()?.as_bytes())
            } else {
                hash(flat.as_bytes())
            };
            (key, Coverage::Flat(Vec::new()))
        } else {
            (
                self.source_key()?,
                Coverage::Source {
                    witness: self.witness(context),
                    records: 0,
                    tracked_pages: 0,
                    directory_pages: 0,
                    gaps: Vec::new(),
                },
            )
        };
        Some(Capture {
            key,
            coverage,
            directories: BTreeMap::new(),
            directory_bytes: 0,
            observed: context
                .now_ms
                .min(context.docker_snapshot_at_ms.unwrap_or(context.now_ms)),
        })
    }
}

impl Capture {
    pub fn directory_batch_full(&self) -> bool {
        // A single final path can cross this soft limit by at most one
        // JSON-escaped filesystem path, still inside the 256 KiB turn.
        self.directories.len() >= DIRECTORY_PAGE || self.directory_bytes >= 128 * 1024
    }

    /// Adding an ignored build below a nested source folder changes neither
    /// the top directory nor ordinary Git status. Bind every directory we
    /// enumerated so a restart can check membership without reading its files.
    pub fn note_directory(&mut self, path: &Path) {
        if let Coverage::Source { witness, .. } = &mut self.coverage
            && witness.is_some()
        {
            if let Some(value) = path.to_str().and_then(|_| directory_stamp(path)) {
                // Allow six bytes per path byte for JSON control escapes.
                self.directory_bytes += path.as_os_str().len() * 6 + value.len() + 8;
                self.directories.insert(path.to_owned(), value);
            } else {
                // Still finish ordinary discovery and use this route only as
                // a scheduling hint next time. Never reuse an incomplete proof.
                *witness = None;
            }
        }
    }

    pub fn save(
        &mut self,
        pass: &ScanPass,
        backend: &HostBackend,
        out: &Discovery,
        measurements: &BTreeMap<String, String>,
    ) -> Result<(), ProtocolError> {
        let db = &backend.database;
        let tracked = &out.tracked_source_directories;
        if let Coverage::Source {
            records,
            tracked_pages,
            directory_pages,
            ..
        } = &mut self.coverage
        {
            // Publish tracked exceptions to this pass only once the complete
            // checkout has been sealed. A failed traversal cannot retire rows.
            if !tracked.is_empty() {
                pass.save_tracked_coverage(db, &self.key, *tracked_pages, tracked, self.observed)?;
            }
            if !self.directories.is_empty() {
                pass.save_directories(
                    db,
                    &self.key,
                    *directory_pages,
                    &self.directories,
                    self.observed,
                )?;
            }
            if !out.records.is_empty() {
                pass.save(
                    db,
                    Some(&self.key),
                    &out.records,
                    &BTreeSet::new(),
                    measurements,
                )?;
            }
            *records += out.records.len();
            *tracked_pages += usize::from(!tracked.is_empty());
            *directory_pages += usize::from(!self.directories.is_empty());
            self.directories.clear();
            self.directory_bytes = 0;
        } else {
            pass.save(db, Some(&self.key), &out.records, tracked, measurements)?;
        }
        Ok(())
    }
}

impl SourceCursor {
    // Visit untouched checkouts first, then the least recently interrupted,
    // then the oldest completed observations. Keep discovery order for ties.
    // Keep the existing source-before-registered-root precedence for aliases.
    pub(super) fn schedule_sources(
        &mut self,
        backend: &HostBackend,
        context: &Context,
    ) -> Result<(), ProtocolError> {
        let pass = context.scan_pass.as_ref().expect("resumed scan");
        let keys = self
            .unchecked
            .iter()
            .take(PAGE)
            .filter_map(SourceRoot::source_key)
            .collect::<Vec<_>>();
        let priorities = pass.source_priorities(&backend.database, &keys)?;
        for root in self.unchecked.drain(..PAGE.min(self.unchecked.len())) {
            let order = if root.git.is_none() {
                Some(SourcePriority::Configured)
            } else {
                root.source_key()
                    .and_then(|key| priorities.get(&key).copied())
            };
            if let Some(priority) = order {
                self.deferred.insert((priority, self.deferred.len()), root);
            } else {
                self.roots.push_back(root);
            }
        }
        Ok(())
    }

    pub(super) fn begin_root(
        &mut self,
        backend: &HostBackend,
        context: &Context,
        root: &SourceRoot,
    ) -> Result<(), ProtocolError> {
        let Some(pass) = &context.scan_pass else {
            return Ok(());
        };
        let Some(capture) = root.capture(context) else {
            self.recapture = false;
            return Ok(());
        };
        if !self.recapture
            && let Some((previous, observed)) =
                pass.resume_root(&backend.database, &capture.key, context.now_ms)?
            && let Some(resume) = Resume::new(root, &capture, previous, observed)
        {
            self.resume = Some(resume);
            return Ok(());
        }
        if root.git.is_some() {
            pass.start_source(&backend.database, &capture.key, context.now_ms)?;
        }
        self.recapture = false;
        self.capture = Some(capture);
        Ok(())
    }

    pub(super) fn seal_root(
        &mut self,
        backend: &HostBackend,
        context: &Context,
        root: &SourceRoot,
        out: &mut Discovery,
    ) -> Result<(), ProtocolError> {
        let Some(capture) = self.capture.as_ref() else {
            return Ok(());
        };
        let pass = context.scan_pass.as_ref().expect("durable scan");
        if let Coverage::Source {
            witness: Some(witness),
            ..
        } = &capture.coverage
            && root.witness(context).as_ref() != Some(witness)
        {
            // This pass's unsealed rows are excluded from publication, even
            // if a prior attempt lost the database connection after commit.
            pass.invalidate_root(&backend.database, &capture.key)?;
            self.capture = None;
            self.gap(out, "source_changed_during_discovery");
            return Ok(());
        }
        pass.finish_root(
            &backend.database,
            &capture.key,
            &capture.coverage,
            capture.observed,
        )?;
        let observed = capture.observed;
        if let Coverage::Source { tracked_pages, .. } = capture.coverage
            && tracked_pages != 0
        {
            self.resume = Some(Resume {
                key: capture.key.clone(),
                observed: capture.observed,
                check: None,
                tracked_pages,
                next_tracked: 0,
                adopt: false,
                after: String::new(),
            });
        }
        self.capture = None;
        self.note_source_age(observed);
        Ok(())
    }
}

pub(super) struct Resume {
    key: String,
    observed: u64,
    check: Option<Check>,
    tracked_pages: usize,
    next_tracked: usize,
    adopt: bool,
    after: String,
}

struct Check {
    root: SourceRoot,
    witness: String,
    remaining: usize,
    page: VecDeque<Record>,
    after: String,
    more: bool,
    walk: Option<fs::MeasurementCursor>,
    checked_tracked: usize,
    directories_left: usize,
    paths: VecDeque<PathCheck>,
}

enum PathCheck {
    Directory(PathBuf, String),
    Tracked(PathBuf),
}

pub(super) enum ResumeStep {
    Continue,
    Done(u64),
    Recapture(Box<SourceRoot>),
}

impl Resume {
    fn new(
        root: &SourceRoot,
        capture: &Capture,
        previous: Coverage,
        observed: u64,
    ) -> Option<Self> {
        let (check, tracked_pages) = match (&capture.coverage, previous) {
            (Coverage::Flat(_), Coverage::Flat(gaps)) if gaps.is_empty() => (None, 0),
            (
                Coverage::Source {
                    witness: Some(witness),
                    ..
                },
                Coverage::Source {
                    witness: Some(old),
                    records,
                    tracked_pages,
                    directory_pages,
                    gaps,
                },
            ) if *witness == old && gaps.is_empty() => (
                Some(Check {
                    root: root.clone(),
                    witness: old,
                    remaining: records,
                    page: VecDeque::new(),
                    after: String::new(),
                    more: true,
                    walk: None,
                    checked_tracked: 0,
                    directories_left: directory_pages,
                    paths: VecDeque::new(),
                }),
                tracked_pages,
            ),
            _ => return None,
        };
        Some(Self {
            key: capture.key.clone(),
            observed,
            check,
            tracked_pages,
            next_tracked: 0,
            adopt: true,
            after: String::new(),
        })
    }

    pub(super) fn step(
        &mut self,
        backend: &HostBackend,
        context: &Context,
        budget: DiscoveryBudget,
    ) -> Result<ResumeStep, ProtocolError> {
        let pass = context.scan_pass.as_ref().expect("durable scan");
        if let Some(check) = self.check.as_mut() {
            match check.step(backend, context, &self.key, self.tracked_pages, budget)? {
                None => return Ok(ResumeStep::Continue),
                Some(false) => return Ok(ResumeStep::Recapture(Box::new(check.root.clone()))),
                Some(true) => {}
            }
        }
        if self.adopt {
            if let Some(next) = pass.adopt_root(&backend.database, &self.key, &self.after)? {
                self.after = next;
                return Ok(ResumeStep::Continue);
            }
            // Staging is paged. If the owner changed a source during adoption,
            // unseal its staged rows before projecting any tracked exceptions.
            if let Some(check) = self.check.as_ref()
                && (check.root.witness(context).as_ref() != Some(&check.witness)
                    || pass
                        .resume_root(&backend.database, &self.key, context.now_ms)?
                        .is_none())
            {
                pass.invalidate_root(&backend.database, &self.key)?;
                return Ok(ResumeStep::Recapture(Box::new(check.root.clone())));
            }
            self.check = None;
            self.adopt = false;
        }
        if self.next_tracked < self.tracked_pages {
            let paths = pass
                .tracked_coverage(&backend.database, &self.key, self.next_tracked)?
                .ok_or_else(|| super::unavailable("source_coverage_incomplete"))?;
            pass.save(&backend.database, None, &[], &paths, &BTreeMap::new())?;
            self.next_tracked += 1;
            return Ok(ResumeStep::Continue);
        }
        Ok(ResumeStep::Done(self.observed))
    }
}

impl Check {
    fn matches(&self, record: &Record, context: &Context) -> bool {
        let Locator::Directory {
            path,
            device,
            inode,
            root,
            git_root,
        } = &record.locator
        else {
            return false;
        };
        let Some(at) = record.artifact.verified_at_ms else {
            return false;
        };
        if root != &self.root.path
            || git_root != &self.root.git
            || self.root.repository_id != record.artifact.repository_id
            || !path.starts_with(root)
            || record.private_aliases.as_slice() != std::slice::from_ref(path)
            || fs::identity(path).ok() != Some((*device, *inode))
            || record.ignored_review.as_ref() != context.ignored_reviews.get(&record.resource_key)
            || !(context.now_ms.saturating_sub(OBSERVATION_FRESH_MS)..=context.now_ms).contains(&at)
        {
            return false;
        }
        let mut current = record.clone();
        super::finalize_ancestors(&mut current);
        current.ancestor_keys == record.ancestor_keys
    }

    fn step(
        &mut self,
        backend: &HostBackend,
        context: &Context,
        key: &str,
        tracked_pages: usize,
        budget: DiscoveryBudget,
    ) -> Result<Option<bool>, ProtocolError> {
        let pass = context.scan_pass.as_ref().expect("durable scan");
        let db = &backend.database;
        let started = Instant::now();
        if self.paths.is_empty() && self.directories_left != 0 {
            let Some(paths) = pass.directories(db, key, self.directories_left - 1)? else {
                return Ok(Some(false));
            };
            self.paths.extend(
                paths
                    .into_iter()
                    .map(|(p, stamp)| PathCheck::Directory(p, stamp)),
            );
            self.directories_left -= 1;
        }
        if self.paths.is_empty() && self.checked_tracked < tracked_pages {
            let Some(paths) = pass.tracked_coverage(db, key, self.checked_tracked)? else {
                return Ok(Some(false));
            };
            self.paths.extend(paths.into_iter().map(PathCheck::Tracked));
            self.checked_tracked += 1;
        }
        if !self.paths.is_empty() {
            for _ in 0..budget.entries.max(1) {
                let Some(path) = self.paths.pop_front() else {
                    break;
                };
                match path {
                    PathCheck::Directory(p, expected) => {
                        if !p.starts_with(&self.root.path) || directory_stamp(&p) != Some(expected)
                        {
                            return Ok(Some(false));
                        }
                    }
                    PathCheck::Tracked(p) => {
                        // Only a current Git observation may retire an earlier
                        // build classification. Limit each turn to one probe.
                        if !p.starts_with(&self.root.path)
                            || fs::identity(&p).is_err()
                            || !matches!(
                                super::tracked_source_directory(&self.root, &p, context),
                                Ok(true)
                            )
                        {
                            return Ok(Some(false));
                        }
                        break;
                    }
                }
                if started.elapsed() >= budget.elapsed {
                    break;
                }
            }
            return Ok(None);
        }
        if self.page.is_empty() && self.more {
            let rows = pass.captured_page(db, key, &self.after)?;
            let Some(remaining) = self.remaining.checked_sub(rows.len()) else {
                return Ok(Some(false));
            };
            self.remaining = remaining;
            self.more = rows.len() == PAGE;
            if let Some(last) = rows.last() {
                self.after.clone_from(&last.artifact.artifact_id);
            }
            self.page = rows.into();
        }
        let mut left = budget.entries.max(1);
        while let Some(record) = self.page.front() {
            if !self.matches(record, context) {
                return Ok(Some(false));
            }
            // Do not redo a linked checkout's recursive inventory or remote
            // history check. Its observation remains historical. Recheck each
            // generated directory including private inode and link metadata.
            if record.artifact.kind != api::Kind::Worktree {
                if self.walk.is_none() {
                    self.walk = fs::MeasurementCursor::new(&record.private_aliases[0]).ok();
                }
                let Some(walk) = &mut self.walk else {
                    return Ok(Some(false));
                };
                match walk.step(left, budget.elapsed.saturating_sub(started.elapsed())) {
                    Ok(None) => return Ok(None),
                    Ok(Some(m))
                        if m.directory_baseline.is_some()
                            && m.directory_baseline == record.directory_baseline =>
                    {
                        left = left.saturating_sub(m.entries.max(1));
                        self.walk = None;
                    }
                    _ => return Ok(Some(false)),
                }
            } else if !self.root.worktree || record.private_aliases[0] != self.root.path {
                return Ok(Some(false));
            } else {
                left -= 1;
            }
            // Live pins and leases are projected separately. Earlier approval
            // can clear the two ownership holds when reconciliation finds
            // an exact match. Every potentially actionable row must therefore
            // still pass the ordinary consumer, process and mount checks.
            let check_use = record.blockers.iter().all(|hold| {
                matches!(
                    hold.as_str(),
                    "ownership_unknown"
                        | "disposal_not_authorized"
                        | "active_lease"
                        | "explicitly_protected"
                        | "protected_shared_data"
                )
            });
            let check_ignored = record.artifact.kind == api::Kind::Worktree
                && (check_use || record.ignored_review.is_some());
            if check_ignored
                && backend
                    .validate_worktree_ignored(record, &record.private_aliases[0], context)
                    .is_err()
            {
                return Ok(Some(false));
            }
            if check_use {
                let path = &record.private_aliases[0];
                if record.contains_retained_data(&context.retained_process_data)
                    || backend
                        .validate_directory_use(record, path, context, &[])
                        .is_err()
                    || crate::storage::native::validate_mounted_path(record, path, &[]).is_err()
                {
                    return Ok(Some(false));
                }
            }
            self.page.pop_front();
            if check_use || check_ignored || left == 0 || started.elapsed() >= budget.elapsed {
                return Ok(None);
            }
        }
        if self.more {
            return Ok(None);
        }
        Ok(Some(self.remaining == 0))
    }
}
