use super::Projection;
use super::collector_api::intervals::{CollectionRow, CollectionViews};
use devcoordinator2_api::results::{
    UsageCoverage, UsageLoading, UsageRepository, UsageRepositoryRow, UsageSnapshot,
};
use devcoordinator2_api::{ErrorCode, ProtocolError};
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const FRESH_FOR: Duration = Duration::from_secs(30);
const MAX_ENTRIES: usize = 128;
const MAX_CACHE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 8 * 1024 * 1024;
// Query state can change while a saved measurement is retained. Reserve
// space even when the initial response contains no loading information.
const LOADING_BYTES: usize = 512;
// In-flight list rows share a lease per source. Charge each row even if it
// becomes the last owner of the socket identity, opening key and snapshot.
const LEASE_BYTES_PER_SOURCE: usize = 2048;
// A repository list retains only its small wire projection, in bounded
// pages. Even empty or blocked rows count against the same byte budget.
const ROWS_PER_PAGE: usize = 32;
const MAX_PENDING: usize = 32;
pub(super) const MAX_WAIT: Duration = Duration::from_millis(650);

// Overlapping ranges may share a display interval. Only this small timing
// marker is shared. Each range still owns its cutoff, loaders and source pins.
type Sweep = Arc<[u8; 32]>;

pub(super) type Prepare = Box<dyn FnOnce(CollectionRow) + Send>;
type Load = Box<dyn FnOnce() -> Result<(Display, u64), ProtocolError> + Send>;
struct Loader {
    prepare: Option<(Prepare, CollectionRow)>,
    load: Load,
}
enum Step {
    Prepare(Prepare, CollectionRow),
    Load(usize, String, Load),
}
type Batch = VecDeque<(usize, String, Loader)>;

pub(super) struct Window {
    pub key: String,
    pub cutoff_ms: u64,
    pub empty: UsageRepository,
    pub projection: Projection,
    pub prepare: Option<Prepare>,
    pub load: Box<dyn FnOnce(u64, Projection) -> Result<UsageRepository, ProtocolError> + Send>,
}

#[derive(Clone, Default)]
pub(crate) struct UsageCache(Arc<(Mutex<State>, Condvar)>);
#[derive(Default)]
struct State {
    entries: HashMap<usize, Page>,
    pending: VecDeque<Batch>,
    running: bool,
}
struct Page {
    scope: Option<String>,
    rows: HashMap<String, Entry>,
    touched: Instant,
    bytes: usize,
}

impl Page {
    fn refreshing(&self) -> bool {
        self.rows.values().any(|entry| entry.refreshing)
    }
}

impl State {
    // A row's full key, never its position in a list or a page, controls reuse.
    // Reordered and overlapping requests can share work across page boundaries.
    fn find(&self, scope: Option<&str>, key: &str) -> Option<usize> {
        self.entries.iter().find_map(|(&id, page)| {
            (page.scope.as_deref() == scope && page.rows.contains_key(key)).then_some(id)
        })
    }

    fn restart_collection(
        &mut self,
        previous: &Arc<CollectionViews>,
        retry: &Arc<CollectionViews>,
    ) {
        let matches = |entry: &Entry| matches!(&entry.projection, Some(Projection::Collection(row)) if Arc::ptr_eq(&row.views, previous));
        // There is just one worker. Remove its remaining loaders for this
        // exact lease before making the rows eligible for another admission.
        // Other ranges, scopes and detail reads keep their place in the queue.
        self.pending.retain_mut(|batch| {
            batch.retain(|(id, key, _)| !matches(&self.entries[id].rows[key]));
            !batch.is_empty()
        });
        for page in self.entries.values_mut() {
            for entry in page.rows.values_mut().filter(|entry| matches(entry)) {
                if let Some(Projection::Collection(row)) = &mut entry.projection {
                    row.views = retry.clone();
                }
                // Discard only the incomplete publication. The last completed
                // list remains available throughout a warm restart.
                match std::mem::replace(&mut entry.cycle, CollectionCycle::Saved) {
                    CollectionCycle::Ready { bytes, .. } => page.bytes -= bytes,
                    CollectionCycle::Saved => {}
                    CollectionCycle::Cold | CollectionCycle::Abandoned => {
                        entry.cycle = CollectionCycle::Abandoned;
                        entry.updated_at_ms = None;
                    }
                }
                entry.refresh_failed = false;
                entry.completed = None;
                entry.refreshing = false;
            }
        }
    }

    // Join only an unfinished sweep with exactly the same membership. Once
    // its last row completes, a later visit starts an independent interval.
    fn sweep(&mut self, scope: &str, membership: [u8; 32]) -> Sweep {
        let active = self
            .entries
            .values()
            .filter(|page| page.scope.is_some())
            .find_map(|page| {
                page.rows.values().find_map(|entry| {
                    let sweep = entry.sweep.as_ref()?;
                    (sweep.as_ref() == &membership && entry.pending(page.touched)).then_some(sweep)
                })
            })
            .cloned();
        let Some(active) = active else {
            return Arc::new(membership);
        };
        // A dashboard can already have a warm range when the other ranges
        // open. Only an actual overlapping read joins it to the same sweep.
        for page in self
            .entries
            .values_mut()
            .filter(|p| p.scope.as_deref() == Some(scope))
        {
            for entry in page.rows.values_mut() {
                if let Some(previous) = &mut entry.sweep
                    && previous.as_ref() == &membership
                    && !Arc::ptr_eq(previous, &active)
                {
                    *previous = active.clone();
                }
            }
        }
        active
    }

    // Install warm replacements together on the first read after all
    // requested rows settle. Removed roots cannot delay that handoff.
    fn collection_needs_refresh(
        &mut self,
        scope: &str,
        membership: &[u8; 32],
        windows: &[Window],
    ) -> bool {
        let mut revalidate = true;
        let mut ready = Vec::new();
        let mut sweep = None;
        for window in windows {
            let Some(id) = self.find(Some(scope), &window.key) else {
                continue;
            };
            let entry = &self.entries[&id].rows[&window.key];
            let Some(at) = entry.completed else {
                return false;
            };
            revalidate &= at.elapsed() >= FRESH_FOR;
            if sweep.is_none()
                && let Some(current) = &entry.sweep
                && current.as_ref() == membership
            {
                sweep = Some(current.clone());
            }
            if matches!(entry.cycle, CollectionCycle::Ready { .. }) {
                ready.push((id, &window.key));
            }
        }
        for (id, key) in ready {
            let page = self.entries.get_mut(&id).unwrap();
            let entry = page.rows.get_mut(key).unwrap();
            if let CollectionCycle::Ready {
                report,
                bytes,
                updated_at_ms,
            } = std::mem::take(&mut entry.cycle)
            {
                if matches!(&entry.projection, Some(Projection::Collection(row)) if row.views.exhausted())
                    && report.coverage().available_collectors != 0
                {
                    // A partial replacement cannot be combined with saved
                    // values from the previous publication. A newly proven
                    // absent mapping still supersedes an old measurement.
                    page.bytes -= bytes;
                    entry.refresh_failed = true;
                    entry.failure_events = Box::new([("api_snapshot_expired".into(), 1)]);
                } else {
                    page.bytes -= entry.bytes;
                    entry.report = report;
                    entry.bytes = bytes;
                    entry.updated_at_ms = updated_at_ms;
                }
            }
        }
        // A faster range must still be readable when its slow sibling
        // finishes. Do not extend the interval for unrelated lists, detail
        // reads or producer publication backlog.
        revalidate
            && !sweep.is_some_and(|sweep| {
                self.entries.values().any(|page| {
                    page.scope.as_deref().is_some_and(|name| name != scope)
                        && page.rows.values().any(|entry| {
                            entry
                                .sweep
                                .as_ref()
                                .is_some_and(|other| Arc::ptr_eq(other, &sweep))
                                && (entry.pending(page.touched)
                                    || entry.completed.is_some_and(|at| at.elapsed() < FRESH_FOR))
                        })
                })
            })
    }

    fn reserve(&mut self, page: Option<usize>, growth: usize) -> bool {
        if growth > MAX_ENTRY_BYTES
            || page
                .is_some_and(|id| self.entries[&id].bytes.saturating_add(growth) > MAX_ENTRY_BYTES)
        {
            return false;
        }
        let mut bytes = self.entries.values().map(|p| p.bytes).sum::<usize>();
        while bytes.saturating_add(growth) > MAX_CACHE_BYTES
            || (page.is_none() && self.entries.len() >= MAX_ENTRIES)
        {
            let oldest = self
                .entries
                .iter()
                .filter(|(id, p)| Some(**id) != page && !p.refreshing())
                .min_by_key(|(_, p)| p.touched)
                .map(|(&id, _)| id);
            let Some(id) = oldest else { return false };
            bytes -= self.entries.remove(&id).unwrap().bytes;
        }
        true
    }

    fn allocate(&mut self, scope: Option<&str>, bytes: usize) -> Option<usize> {
        // Details and charts each have their own entry. Only compact rows
        // from the same range, bucket and rate revision can share a page.
        let page = scope.and_then(|scope| {
            self.entries.iter().find_map(|(&id, page)| {
                (page.scope.as_deref() == Some(scope)
                    && page.rows.len() < ROWS_PER_PAGE
                    && page.bytes.saturating_add(bytes) <= MAX_ENTRY_BYTES)
                    .then_some(id)
            })
        });
        if !self.reserve(page, bytes) {
            return None;
        }
        let id = page.unwrap_or_else(|| {
            (0..MAX_ENTRIES)
                .find(|id| !self.entries.contains_key(id))
                .unwrap()
        });
        let page = self.entries.entry(id).or_insert_with(|| Page {
            scope: scope.map(str::to_owned),
            rows: HashMap::new(),
            touched: Instant::now(),
            bytes: 0,
        });
        page.bytes += bytes;
        Some(id)
    }
}

#[derive(Clone, serde::Serialize)]
#[serde(untagged)]
enum Display {
    Detail(Box<UsageRepository>),
    Row(Box<UsageRepositoryRow>),
}

impl Display {
    fn new(report: UsageRepository, compact: bool) -> Self {
        if !compact {
            return Self::Detail(Box::new(report));
        }
        let wall = &report.time.execution_wall;
        Self::Row(Box::new(UsageRepositoryRow {
            repository_id: report.repository_id,
            display_name: report.display_name,
            range: report.range,
            execution_wall_ms: (report.coverage.available_collectors > 0
                && (wall.measured_ms != 0 || wall.unknown_intervals == 0))
                .then_some(wall.measured_ms),
            coverage: report.coverage,
            total_tokens: report.totals.total_tokens,
            model_requests: report.totals.model_requests,
            tool_calls: report.totals.tool_calls,
            cost: report.totals.cost,
        }))
    }

    fn coverage(&self) -> &UsageCoverage {
        match self {
            Self::Detail(r) => &r.coverage,
            Self::Row(r) => &r.coverage,
        }
    }

    fn coverage_mut(&mut self) -> &mut UsageCoverage {
        match self {
            Self::Detail(r) => &mut r.coverage,
            Self::Row(r) => &mut r.coverage,
        }
    }

    fn has_detail(&self) -> bool {
        match self {
            Self::Detail(r) => r.totals.model_requests.is_some() && r.totals.total_tokens.is_some(),
            Self::Row(r) => r.model_requests.is_some() && r.total_tokens.is_some(),
        }
    }
}

// A cold list can publish its first observations as they arrive. When
// revalidating, keep the previous list in place until the new view survives
// the whole sweep. Both compact projections count against the page budget.
#[derive(Default)]
enum CollectionCycle {
    #[default]
    Cold,
    Abandoned,
    Saved,
    Ready {
        report: Display,
        bytes: usize,
        updated_at_ms: Option<u64>,
    },
}

struct Entry {
    repository_id: String,
    report: Display,
    sweep: Option<Sweep>,
    projection: Option<Projection>,
    cutoff_ms: u64,
    completed: Option<Instant>,
    cycle: CollectionCycle,
    refreshing: bool,
    refresh_failed: bool,
    failure_events: Box<[(String, u64)]>,
    updated_at_ms: Option<u64>,
    bytes: usize,
}

impl Entry {
    fn pending(&self, touched: Instant) -> bool {
        // An unfinished row that needs another poll must not block other
        // ranges indefinitely if its caller stopped asking for the list.
        self.refreshing || (self.completed.is_none() && touched.elapsed() < FRESH_FOR)
    }
}

impl UsageCache {
    pub(super) fn prepared_row(
        &self,
        repository: &super::RepositoryRecord,
    ) -> Option<CollectionRow> {
        let state = self.0.0.lock().ok()?;
        state
            .entries
            .values()
            .filter(|page| page.scope.is_some())
            .flat_map(|page| page.rows.values())
            .filter(|entry| {
                entry.repository_id == repository.repository_id
                    && (entry.refreshing
                        || entry.completed.is_some_and(|at| at.elapsed() < FRESH_FOR))
            })
            .find_map(|entry| match &entry.projection {
                Some(Projection::Collection(row))
                    if row.has_confirmation(&repository.root_path) =>
                {
                    Some(row.clone())
                }
                _ => None,
            })
    }

    #[cfg(test)]
    pub(crate) fn get(
        &self,
        key: String,
        empty: UsageRepository,
        load: impl FnOnce() -> Result<UsageRepository, ProtocolError> + Send + 'static,
    ) -> UsageRepository {
        self.get_window(key, 0, empty, move |_| load())
    }

    #[cfg(test)]
    fn get_window(
        &self,
        key: String,
        cutoff_ms: u64,
        empty: UsageRepository,
        load: impl FnOnce(u64) -> Result<UsageRepository, ProtocolError> + Send + 'static,
    ) -> UsageRepository {
        self.one(Window {
            key,
            cutoff_ms,
            empty,
            projection: Projection::Tokens,
            prepare: None,
            load: Box::new(move |cutoff, _| load(cutoff)),
        })
    }

    fn admit(
        state: &mut State,
        batch: &mut Batch,
        scope: Option<&str>,
        sweep: Option<&Sweep>,
        window: Window,
        revalidate: bool,
    ) -> Display {
        let Window {
            key,
            cutoff_ms,
            empty,
            projection,
            prepare,
            load,
        } = window;
        let room = state.pending.len() < MAX_PENDING;
        let compact = scope.is_some();
        let mut empty = Some(empty);
        let id = if let Some(id) = state.find(scope, &key) {
            id
        } else {
            let empty = empty.take().unwrap();
            let repository_id = empty.repository_id.clone();
            let mut report = Display::new(empty, compact);
            let bytes = report_bytes(&key, &report);
            let Some((id, bytes)) = bytes
                .filter(|_| room || compact)
                .and_then(|bytes| state.allocate(scope, bytes).map(|id| (id, bytes)))
            else {
                // Capacity pressure is not a failed source read. Collection
                // continuations retry admission once the bounded queue drains.
                let deferred = compact && bytes.is_some();
                report.coverage_mut().snapshot = Some(UsageSnapshot {
                    updated_at_ms: None,
                    refreshing: deferred,
                    refresh_failed: !deferred,
                    progress_completed: None,
                    progress_total: None,
                    progress_stage: deferred.then(|| "cache_refresh".into()),
                });
                return report;
            };
            state.entries.get_mut(&id).unwrap().rows.insert(
                key.clone(),
                Entry {
                    repository_id,
                    report,
                    sweep: None,
                    projection: None,
                    cutoff_ms,
                    completed: None,
                    cycle: CollectionCycle::Cold,
                    refreshing: false,
                    refresh_failed: false,
                    failure_events: Box::default(),
                    updated_at_ms: None,
                    bytes,
                },
            );
            id
        };
        let page = state.entries.get_mut(&id).unwrap();
        page.touched = Instant::now();
        let entry = page.rows.get_mut(&key).unwrap();
        let start = !entry.refreshing
            && entry
                .completed
                .is_none_or(|at| revalidate && at.elapsed() >= FRESH_FOR);
        if start && (room || compact) {
            // Pending source reads keep both the original cutoff and the
            // batch's published view. A replacement loader built by a later
            // continuation must not create another lease for the same row.
            if entry.completed.take().is_some() {
                entry.cutoff_ms = cutoff_ms;
                entry.projection = None;
                if compact && entry.updated_at_ms.is_some() {
                    entry.cycle = CollectionCycle::Saved;
                }
            }
            entry.refreshing = room;
            entry.refresh_failed = false;
            if entry.projection.is_none() {
                entry.sweep = sweep.cloned();
            }
            let projection = entry.projection.get_or_insert(projection);
            if room {
                let cutoff_ms = entry.cutoff_ms;
                let projection = projection.clone();
                let prepare = match (&projection, prepare) {
                    (Projection::Collection(row), Some(prepare)) => Some((prepare, row.clone())),
                    _ => None,
                };
                batch.push_back((
                    id,
                    key,
                    Loader {
                        prepare,
                        load: Box::new(move || {
                            let report = load(cutoff_ms, projection)?;
                            let generated = report.generated_at_ms;
                            Ok((Display::new(report, compact), generated))
                        }),
                    },
                ));
            }
        }
        let mut report = if matches!(entry.cycle, CollectionCycle::Abandoned) {
            Display::new(empty.expect("only an existing list row can expire"), true)
        } else {
            entry.report.clone()
        };
        if entry.refresh_failed && !entry.failure_events.is_empty() {
            let events = &mut report.coverage_mut().events;
            events.insert("api_snapshot_stale".into(), 1);
            events.extend(entry.failure_events.iter().cloned());
        }
        let source = report.coverage_mut().snapshot.take();
        let refreshing = entry.refreshing
            || (compact && start && !room)
            || matches!(entry.cycle, CollectionCycle::Ready { .. });
        report.coverage_mut().snapshot = Some(UsageSnapshot {
            updated_at_ms: entry.updated_at_ms,
            refreshing: refreshing || source.as_ref().is_some_and(|s| s.refreshing),
            refresh_failed: entry.refresh_failed
                || (!compact && start && !room)
                || source.as_ref().is_some_and(|s| s.refresh_failed),
            progress_completed: source.as_ref().and_then(|s| s.progress_completed),
            progress_total: source.as_ref().and_then(|s| s.progress_total),
            // The merged refreshing flag also includes producer publication
            // backlog. Keep a cache refresh distinguishable until it finishes.
            progress_stage: if refreshing {
                Some("cache_refresh".into())
            } else {
                source.as_ref().and_then(|s| s.progress_stage.clone())
            },
        });
        report
    }

    pub(super) fn one(&self, window: Window) -> UsageRepository {
        let Display::Detail(report) = self.windows(None, [window]).pop().unwrap() else {
            unreachable!("detail and collection keys are distinct")
        };
        *report
    }

    pub(super) fn collection(
        &self,
        scope: &str,
        membership: [u8; 32],
        windows: impl IntoIterator<Item = Window>,
    ) -> Vec<UsageRepositoryRow> {
        self.windows(Some((scope, membership)), windows)
            .into_iter()
            .map(|report| {
                let Display::Row(row) = report else {
                    unreachable!("detail and collection keys are distinct")
                };
                *row
            })
            .collect()
    }

    // One batch per request, one loader per exact window. The same worker
    // rotates between batches after each row, including detail/chart reads.
    fn windows(
        &self,
        collection: Option<(&str, [u8; 32])>,
        windows: impl IntoIterator<Item = Window>,
    ) -> Vec<Display> {
        let windows = windows.into_iter().collect::<Vec<_>>();
        let (state, changed) = &*self.0;
        let mut state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A collection can take longer than the display freshness interval.
        // Start that interval at completion of the last requested row. A
        // removed repository cannot hold back the remaining rows, and new
        // roots or unfinished rows are always eligible for cold admission.
        let revalidate = collection.is_none_or(|(scope, membership)| {
            state.collection_needs_refresh(scope, &membership, &windows)
        });
        let scope = collection.map(|(scope, _)| scope);
        let sweep = collection.map(|(scope, membership)| state.sweep(scope, membership));
        let mut batch = Batch::new();
        let mut reports = windows
            .into_iter()
            .map(|window| {
                Self::admit(
                    &mut state,
                    &mut batch,
                    scope,
                    sweep.as_ref(),
                    window,
                    revalidate,
                )
            })
            .collect::<Vec<_>>();
        if !batch.is_empty() {
            state.pending.push_back(batch);
        }
        let spawn = !state.running && !state.pending.is_empty();
        if spawn {
            state.running = true;
        }
        drop(state);
        if spawn {
            let cache = self.clone();
            if std::thread::Builder::new()
                .name("usage-refresh".into())
                .spawn(move || cache.run())
                .is_err()
            {
                let mut state = self
                    .0
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.running = false;
                for (id, key, _) in std::mem::take(&mut state.pending).into_iter().flatten() {
                    if let Some(entry) = state
                        .entries
                        .get_mut(&id)
                        .and_then(|page| page.rows.get_mut(&key))
                    {
                        entry.refreshing = false;
                        entry.refresh_failed = true;
                    }
                }
                for report in &mut reports {
                    if let Some(snapshot) = report.coverage_mut().snapshot.as_mut()
                        && snapshot.progress_stage.as_deref() == Some("cache_refresh")
                    {
                        snapshot.refreshing = false;
                        snapshot.refresh_failed = true;
                        snapshot.progress_stage = None;
                    }
                }
                changed.notify_all();
            }
        }
        reports
    }
    fn run(&self) {
        loop {
            let next = {
                let mut state = self
                    .0
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match state.pending.pop_front() {
                    Some(mut batch) => {
                        // Resolve the batch's identities before borrowing a
                        // compact view. Missing roots and slow handshakes
                        // otherwise let an idle pin expire between rows.
                        // Every step yields to waiting batches as before.
                        let (id, key, mut job) = batch.pop_front().unwrap();
                        let step = if let Some((prepare, row)) = job.prepare.take() {
                            batch.push_back((id, key, job));
                            Step::Prepare(prepare, row)
                        } else {
                            Step::Load(id, key, job.load)
                        };
                        if !batch.is_empty() {
                            state.pending.push_back(batch);
                        }
                        Some(step)
                    }
                    None => {
                        state.running = false;
                        None
                    }
                }
            };
            let (id, key, load) = match next {
                None => return,
                Some(Step::Prepare(prepare, row)) => {
                    // A panic leaves no identity proof. The queued load
                    // reports that failure without querying the collector.
                    let _ = catch_unwind(AssertUnwindSafe(|| prepare(row)));
                    continue;
                }
                Some(Step::Load(id, key, load)) => (id, key, load),
            };
            let result = catch_unwind(AssertUnwindSafe(load)).unwrap_or_else(|_| {
                Err(ProtocolError::new(
                    ErrorCode::InternalError,
                    "usage refresh failed",
                ))
            });
            self.finish(id, &key, result);
        }
    }
    fn finish(&self, id: usize, key: &str, result: Result<(Display, u64), ProtocolError>) {
        // Measure the returned projection before locking. A large detail
        // report must not prevent unrelated readers from seeing their rows.
        let bytes = result.as_ref().ok().and_then(|(r, _)| report_bytes(key, r));
        let pending = result
            .as_ref()
            .is_ok_and(|(report, _)| super::source_read_pending(report.coverage()));
        let (state, changed) = &*self.0;
        let mut state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Refreshing rows pin the page until their loader returns.
        let entry = &state.entries[&id].rows[key];
        if let Some(Projection::Collection(row)) = &entry.projection
            && let Some(retry) = row.views.restart()
        {
            let previous = row.views.clone();
            state.restart_collection(&previous, &retry);
            changed.notify_all();
            return;
        }
        let old_bytes = entry.bytes;
        let usable = result.as_ref().is_ok_and(|(report, _)| {
            // A partial token headline helps on a cold read. It must
            // never evict a saved report that also has rich detail.
            let coverage = report.coverage();
            let loses_detail = entry.report.has_detail()
                && coverage
                    .unavailable_reasons
                    .contains_key("detail_unavailable");
            // Confirmed mapping or attribution gaps supersede a previous
            // measurement. A real error from any source still fails refresh.
            let unmapped = coverage.available_collectors == 0
                && !coverage.unavailable_reasons.is_empty()
                && coverage.unavailable_reasons.keys().all(|r| {
                    matches!(
                        r.as_str(),
                        "mapping_unavailable"
                            | "worktree_mapping_unavailable"
                            | "worktree_attribution_unavailable"
                    )
                });
            unmapped
                || (!loses_detail
                    && !coverage
                        .unavailable_reasons
                        .contains_key("source_unavailable")
                    && (matches!(entry.cycle, CollectionCycle::Abandoned)
                        || coverage.available_collectors
                            >= entry.report.coverage().available_collectors)
                    && (coverage.available_collectors > 0 || coverage.configured_collectors == 0))
        });
        let retain = matches!(entry.cycle, CollectionCycle::Saved);
        let replace = (usable || entry.updated_at_ms.is_none())
            && !(retain && pending)
            && bytes.is_some_and(|bytes| {
                state.reserve(
                    Some(id),
                    if retain {
                        bytes
                    } else {
                        bytes.saturating_sub(old_bytes)
                    },
                )
            });
        let page = state.entries.get_mut(&id).unwrap();
        let entry = page.rows.get_mut(key).unwrap();
        entry.failure_events = Box::default();
        if let Ok((mut report, generated_at_ms)) = result {
            if replace {
                let updated_at_ms = usable.then(|| {
                    report
                        .coverage()
                        .snapshot
                        .as_ref()
                        .and_then(|s| s.updated_at_ms)
                        .unwrap_or(generated_at_ms)
                });
                let bytes = bytes.unwrap();
                if retain {
                    entry.report.coverage_mut().loading = None;
                    page.bytes += bytes;
                    entry.cycle = CollectionCycle::Ready {
                        report,
                        bytes,
                        updated_at_ms,
                    };
                } else {
                    entry.updated_at_ms = updated_at_ms;
                    entry.bytes = bytes;
                    page.bytes = page.bytes - old_bytes + bytes;
                    entry.report = report;
                    entry.cycle = CollectionCycle::Cold;
                }
            } else {
                // Preserve the last measured report while replacing its
                // transient loading state with this attempt's metadata.
                entry.report.coverage_mut().loading =
                    report.coverage_mut().loading.take().filter(loading_fits);
                if !pending && entry.updated_at_ms.is_some() {
                    // Report failed attempts as events on the retained data.
                    // Only the already-public categories may cross this
                    // boundary, never the underlying protocol error or detail.
                    entry.failure_events = failure_events(report.coverage());
                }
            }
        }
        let usable = usable && replace;
        entry.refresh_failed = !usable && !pending;
        if !pending && !usable {
            let coverage = entry.report.coverage_mut();
            coverage.loading = None;
            coverage
                .unavailable_reasons
                .retain(|key, _| !super::collector_api::is_pending(key));
            coverage
                .events
                .retain(|key, _| !super::collector_api::is_pending(key));
            if let Some(snapshot) = &mut coverage.snapshot
                && snapshot.progress_stage.as_deref() == Some("source_read")
            {
                snapshot.progress_stage = None;
                snapshot.refreshing = coverage.sources.iter().any(super::source_publishing);
            }
        }
        entry.refreshing = false;
        if !pending && page.scope.is_none() {
            entry.projection = None;
        }
        // A foreground pending response is not a completed display
        // snapshot. The next read must consult the source query cache
        // instead of retaining an empty result for thirty seconds.
        entry.completed = (!pending).then(Instant::now);
        changed.notify_all();
    }
    pub(crate) fn wait(&self, repository_id: Option<&str>) {
        self.wait_while(Instant::now() + MAX_WAIT, |state| {
            state
                .entries
                .values()
                // A repository detail or chart continuation has no
                // dependency on compact list rows for that repository.
                .filter(|page| repository_id.is_none() || page.scope.is_none())
                .flat_map(|page| page.rows.values())
                .any(|e| e.refreshing && repository_id.is_none_or(|id| e.repository_id == id))
        });
    }

    pub(super) fn wait_for_collection(&self, scope: &str, deadline: Instant) {
        self.wait_while(deadline, |state| {
            state
                .entries
                .values()
                .any(|page| page.scope.as_deref() == Some(scope) && page.refreshing())
        });
    }

    fn wait_while(&self, deadline: Instant, pending: impl Fn(&mut State) -> bool) {
        let state = self
            .0
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _waited = self
            .0
            .1
            .wait_timeout_while(
                state,
                deadline.saturating_duration_since(Instant::now()),
                pending,
            )
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }

    #[cfg(test)]
    pub(crate) fn wait_until_idle(&self, deadline: Instant) -> bool {
        let (guard, changed) = &*self.0;
        let mut state = guard.lock().unwrap();
        while state.entries.values().any(Page::refreshing) {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (updated, waited) = changed.wait_timeout(state, remaining).unwrap();
            state = updated;
            if waited.timed_out() && state.entries.values().any(Page::refreshing) {
                return false;
            }
        }
        true
    }
}

// On terminal failure there is no query loading state. Its reservation
// bounds the compact list of diagnostic categories for the failed attempt.
fn failure_events(coverage: &UsageCoverage) -> Box<[(String, u64)]> {
    let mut remaining = LOADING_BYTES;
    coverage
        .unavailable_reasons
        .iter()
        .take_while(|(reason, _)| {
            let bytes = std::mem::size_of::<(String, u64)>().saturating_add(reason.len());
            let Some(left) = remaining.checked_sub(bytes) else {
                return false;
            };
            remaining = left;
            true
        })
        .map(|(reason, count)| (reason.clone(), *count))
        .collect()
}

fn loading_fits(loading: &UsageLoading) -> bool {
    std::mem::size_of::<UsageLoading>()
        .saturating_add(loading.state.capacity())
        .saturating_add(loading.estimate_basis.as_ref().map_or(0, String::capacity))
        <= LOADING_BYTES
}

// Bound serialization without allocating a second copy. The multiplier covers
// numeric-heavy structs, vectors and owned strings in display projections.
fn report_bytes(key: &str, report: &Display) -> Option<usize> {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, value: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(value.len());
            if self.0 > (MAX_ENTRY_BYTES - LOADING_BYTES) / 8 {
                return Err(std::io::Error::other("snapshot too large"));
            }
            Ok(value.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    // Include the exact key, queued loader and row metadata even before
    // the source answers. The key contains the root and selection strings.
    if report
        .coverage()
        .loading
        .as_ref()
        .is_some_and(|loading| !loading_fits(loading))
    {
        return None;
    }
    let mut count = Counter(key.len().saturating_add(128));
    serde_json::to_writer(&mut count, report).ok()?;
    let leases = match report {
        // Charge even the last owner of a shared display marker.
        Display::Row(row) => (row.coverage.configured_collectors as usize)
            .saturating_mul(LEASE_BYTES_PER_SOURCE)
            .saturating_add(64),
        Display::Detail(_) => 0,
    };
    let bytes = (count.0 * 8 + LOADING_BYTES).saturating_add(leases);
    (bytes <= MAX_ENTRY_BYTES).then_some(bytes)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{RepositoryRecord, combine};
    use devcoordinator2_api::params::UsageRange;
    use std::collections::BTreeMap;
    use std::sync::mpsc;

    impl crate::usage::UsageService {
        pub(crate) fn expire_repository_lists(&self) {
            let mut state = self.usage.cache.0.0.lock().unwrap();
            for page in state.entries.values_mut().filter(|p| p.scope.is_some()) {
                for entry in page.rows.values_mut() {
                    if let Some(at) = &mut entry.completed {
                        *at = Instant::now() - FRESH_FOR;
                    }
                }
            }
        }
    }

    fn report(tokens: Option<u64>) -> UsageRepository {
        let mut report = combine(
            &RepositoryRecord {
                repository_id: "fixture".into(),
                display_name: "Fixture".into(),
                root_path: "/fixture".into(),
            },
            UsageRange::Hours24,
            100,
            0,
            100,
            1,
            &[],
            BTreeMap::new(),
            None,
            0,
        );
        report.totals.total_tokens = tokens;
        report.series[0].total_tokens = tokens;
        report
    }

    // The foreground wait can return a pending snapshot. Assertions about a
    // finished worker need the cache's completion signal instead.
    fn finish_refreshes(cache: &UsageCache) {
        assert!(cache.wait_until_idle(Instant::now() + Duration::from_secs(3)));
    }

    fn expire(cache: &UsageCache, key: &str) {
        cache
            .0
            .0
            .lock()
            .unwrap()
            .entries
            .values_mut()
            .find_map(|page| page.rows.get_mut(key))
            .unwrap()
            .completed = Some(Instant::now() - FRESH_FOR);
    }

    fn list_window(index: usize, cutoff_ms: u64) -> Window {
        Window {
            key: format!("list-{index}"),
            cutoff_ms,
            empty: report(None),
            projection: Projection::Collection(CollectionRow::default()),
            prepare: None,
            load: Box::new(move |cutoff, _| Ok(report(Some(cutoff + index as u64)))),
        }
    }

    #[test]
    fn cold_reads_share_one_refresh_and_wait_for_completion() {
        let cache = UsageCache::default();
        let (release, blocked) = mpsc::channel();
        let started = Instant::now();
        let first = cache.get_window("key".into(), 100, report(None), move |cutoff| {
            assert_eq!(cutoff, 100);
            blocked.recv_timeout(Duration::from_secs(2)).unwrap();
            Ok(report(Some(100)))
        });
        assert!(started.elapsed() < Duration::from_millis(250));
        assert_eq!(first.totals.total_tokens, None);
        let initial_snapshot = first.coverage.snapshot.unwrap();
        assert!(initial_snapshot.refreshing);
        assert_eq!(
            initial_snapshot.progress_stage.as_deref(),
            Some("cache_refresh")
        );
        for _ in 0..10 {
            let duplicate = cache.get_window("key".into(), 200, report(None), |_| {
                panic!("duplicate loader")
            });
            assert!(duplicate.coverage.snapshot.unwrap().refreshing);
        }
        release.send(()).unwrap();
        cache.wait(Some("fixture"));
        let ready = cache.get_window("key".into(), 200, report(None), |_| panic!("fresh loader"));
        assert_eq!(ready.totals.total_tokens, Some(100));
        assert_eq!(
            ready.coverage.snapshot,
            Some(UsageSnapshot {
                updated_at_ms: Some(100),
                refreshing: false,
                refresh_failed: false,
                progress_completed: None,
                progress_total: None,
                progress_stage: None,
            })
        );

        expire(&cache, "key");
        cache.get_window("key".into(), 300, report(None), |cutoff| {
            assert_eq!(
                cutoff, 300,
                "completed observations allow a newer revalidation cutoff"
            );
            let mut pending = report(None);
            pending.coverage.configured_collectors = 1;
            pending
                .coverage
                .unavailable_reasons
                .insert("api_refresh_pending".into(), 1);
            Ok(pending)
        });
        finish_refreshes(&cache);
        let retry = cache.get_window("key".into(), 400, report(None), |cutoff| {
            assert_eq!(
                cutoff, 300,
                "a pending revalidation keeps its existing cutoff"
            );
            let mut published = report(Some(200));
            published.coverage.snapshot = Some(UsageSnapshot {
                updated_at_ms: Some(90),
                refreshing: true,
                refresh_failed: false,
                progress_completed: None,
                progress_total: None,
                progress_stage: None,
            });
            Ok(published)
        });
        assert_eq!(retry.totals.total_tokens, Some(100));
        let snapshot = retry.coverage.snapshot.unwrap();
        assert!(snapshot.refreshing);
        assert!(!snapshot.refresh_failed);
        finish_refreshes(&cache);
        let ready = cache.get_window("key".into(), 400, report(None), |_| {
            panic!("completed source loader")
        });
        assert_eq!(ready.totals.total_tokens, Some(200));
        assert_eq!(ready.generated_at_ms, 100);
        let published = ready.coverage.snapshot.unwrap();
        assert_eq!(published.updated_at_ms, Some(90));
        assert!(published.refreshing, "publication backlog remains explicit");
        assert_eq!(
            published.progress_stage, None,
            "the owned cache refresh ended"
        );
    }

    #[test]
    fn failed_refresh_keeps_saved_data_then_recovers_without_inventing_zero() {
        let cache = UsageCache::default();
        cache.get("key".into(), report(None), || Ok(report(Some(100))));
        finish_refreshes(&cache);
        expire(&cache, "key");
        let saved = cache.get("key".into(), report(None), || {
            let mut failed = report(None);
            failed
                .coverage
                .unavailable_reasons
                .insert("source_unavailable".into(), 1);
            Ok(failed)
        });
        assert_eq!(saved.totals.total_tokens, Some(100));
        finish_refreshes(&cache);
        let failed = cache.get("key".into(), report(None), || panic!("failure cooldown"));
        assert_eq!(failed.totals.total_tokens, Some(100));
        assert!(failed.coverage.snapshot.unwrap().refresh_failed);
        assert_eq!(failed.coverage.events["api_snapshot_stale"], 1);
        assert_eq!(failed.coverage.events["source_unavailable"], 1);
        expire(&cache, "key");
        cache.get("key".into(), report(None), || Ok(report(Some(0))));
        finish_refreshes(&cache);
        let zero = cache.get("key".into(), report(None), || panic!("fresh loader"));
        assert_eq!(zero.totals.total_tokens, Some(0));
        assert!(zero.coverage.events.is_empty());
        assert!(!zero.coverage.snapshot.unwrap().refresh_failed);
        expire(&cache, "key");
        cache.get("key".into(), report(None), || Ok(report(None)));
        finish_refreshes(&cache);
        assert_eq!(
            cache
                .get("key".into(), report(None), || panic!())
                .totals
                .total_tokens,
            None
        );
    }

    #[test]
    fn retained_measurements_update_and_clear_query_loading() {
        use devcoordinator2_api::results::UsageLoading;
        let cache = UsageCache::default();
        let loading = |elapsed| UsageLoading {
            state: "reading".into(),
            elapsed_ms: elapsed,
            estimated_remaining_ms: Some(1_000 - elapsed),
            estimate_samples: 3,
            estimate_basis: Some("recent_comparable_source_reads".into()),
        };
        cache.get("key".into(), report(None), || {
            let mut rich = report(Some(100));
            rich.totals.model_requests = Some(3);
            Ok(rich)
        });
        finish_refreshes(&cache);
        expire(&cache, "key");
        cache.get("key".into(), report(None), move || {
            let mut pending = report(Some(120));
            pending.coverage.configured_collectors = 1;
            pending.coverage.available_collectors = 1;
            pending
                .coverage
                .unavailable_reasons
                .insert("detail_unavailable".into(), 1);
            pending
                .coverage
                .unavailable_reasons
                .insert("api_refresh_pending".into(), 1);
            pending.coverage.loading = Some(loading(100));
            Ok(pending)
        });
        finish_refreshes(&cache);
        let saved = cache.get("key".into(), report(None), move || {
            let mut failed = report(None);
            failed.coverage.configured_collectors = 1;
            failed
                .coverage
                .unavailable_reasons
                .insert("api_read_failed".into(), 1);
            Ok(failed)
        });
        assert_eq!(saved.totals.total_tokens, Some(100));
        assert_eq!(saved.totals.model_requests, Some(3));
        assert!(
            saved.coverage.loading.is_some(),
            "retaining measurements must not drop newer pending metadata"
        );
        finish_refreshes(&cache);
        let failed = cache.get("key".into(), report(None), || panic!("failure cooldown"));
        assert_eq!(failed.totals.total_tokens, Some(100));
        assert_eq!(
            failed.coverage.loading, None,
            "a terminal read error clears an old countdown"
        );
        expire(&cache, "key");
        cache.get("key".into(), report(None), || Ok(report(Some(200))));
        finish_refreshes(&cache);
        let completed = cache.get("key".into(), report(None), || panic!("fresh result"));
        assert_eq!(completed.totals.total_tokens, Some(200));
        assert_eq!(completed.coverage.loading, None);

        let saved_pending = move |cutoff| {
            assert_eq!(cutoff, 100);
            let mut pending = report(Some(100));
            pending.coverage.configured_collectors = 1;
            pending.coverage.available_collectors = 1;
            pending
                .coverage
                .events
                .insert("api_snapshot_stale".into(), 1);
            pending
                .coverage
                .events
                .insert("api_refresh_pending".into(), 1);
            pending.coverage.loading = Some(loading(100));
            pending.coverage.snapshot = Some(UsageSnapshot {
                updated_at_ms: Some(90),
                refreshing: true,
                refresh_failed: false,
                progress_completed: None,
                progress_total: None,
                progress_stage: Some("source_read".into()),
            });
            Ok(pending)
        };
        cache.get_window("saved-pending".into(), 100, report(None), saved_pending);
        finish_refreshes(&cache);
        let saved = cache.get_window("saved-pending".into(), 200, report(None), |cutoff| {
            assert_eq!(
                cutoff, 100,
                "successful stale reads retain their pending source cutoff"
            );
            let mut published = report(Some(200));
            published.coverage.configured_collectors = 1;
            published.coverage.available_collectors = 1;
            published.coverage.snapshot = Some(UsageSnapshot {
                updated_at_ms: Some(95),
                refreshing: true,
                refresh_failed: false,
                progress_completed: None,
                progress_total: None,
                progress_stage: None,
            });
            Ok(published)
        });
        assert_eq!(saved.totals.total_tokens, Some(100));
        assert!(saved.coverage.loading.is_some());
        finish_refreshes(&cache);
        let completed = cache.get_window("saved-pending".into(), 200, report(None), |_| {
            panic!("publication backlog must not start another source read")
        });
        assert_eq!(
            completed.totals.total_tokens,
            Some(200),
            "successful stale results must not hide completed source measurements"
        );
        assert_eq!(completed.coverage.loading, None);
        let snapshot = completed.coverage.snapshot.unwrap();
        assert!(snapshot.refreshing, "publication backlog remains explicit");
        assert!(!snapshot.refresh_failed);
        assert_eq!(snapshot.progress_stage, None);

        // A terminal failure must also clear the prior source stage and
        // pending reason when the display retains an earlier headline.
        cache.get_window("headline".into(), 100, report(None), move |cutoff| {
            let mut headline = saved_pending(cutoff)?;
            headline
                .coverage
                .unavailable_reasons
                .insert("detail_unavailable".into(), 1);
            headline
                .coverage
                .unavailable_reasons
                .insert("api_source_busy".into(), 1);
            Ok(headline)
        });
        finish_refreshes(&cache);
        cache.get("headline".into(), report(None), || {
            let mut failed = report(None);
            failed.coverage.configured_collectors = 1;
            failed
                .coverage
                .unavailable_reasons
                .insert("api_source_unavailable".into(), 1);
            Ok(failed)
        });
        finish_refreshes(&cache);
        let retained = cache.get("headline".into(), report(None), || {
            panic!("failure cooldown")
        });
        assert_eq!(retained.totals.total_tokens, Some(100));
        assert!(retained.coverage.loading.is_none());
        assert!(
            !retained
                .coverage
                .unavailable_reasons
                .contains_key("api_source_busy")
        );
        assert!(!retained.coverage.events.contains_key("api_refresh_pending"));
        let snapshot = retained.coverage.snapshot.unwrap();
        assert!(snapshot.refresh_failed);
        assert!(!snapshot.refreshing);
        assert_eq!(snapshot.progress_stage, None);
    }

    #[test]
    fn missing_repository_history_is_not_a_refresh_failure() {
        for reason in [
            "mapping_unavailable",
            "worktree_mapping_unavailable",
            "worktree_attribution_unavailable",
        ] {
            let cache = UsageCache::default();
            cache.get("key".into(), report(None), || {
                let mut observed = report(Some(100));
                observed.coverage.configured_collectors = 1;
                observed.coverage.available_collectors = 1;
                observed.worktree_scope = Some(devcoordinator2_api::results::UsageWorktreeScope {
                    worktrees: Vec::new(),
                    selected_worktree_ids: None,
                    include_unassigned: false,
                    attribution_available: true,
                });
                Ok(observed)
            });
            finish_refreshes(&cache);
            expire(&cache, "key");
            cache.get("key".into(), report(None), move || {
                let mut missing = report(None);
                missing.coverage.configured_collectors = 1;
                missing.coverage.available_collectors = 0;
                missing
                    .coverage
                    .unavailable_reasons
                    .insert(reason.into(), 1);
                Ok(missing)
            });
            finish_refreshes(&cache);
            let missing = cache.get("key".into(), report(None), || panic!("fresh loader"));
            assert_eq!(missing.totals.total_tokens, None);
            assert!(missing.worktree_scope.is_none());
            assert_eq!(missing.coverage.unavailable_reasons[reason], 1);
            let snapshot = missing.coverage.snapshot.unwrap();
            assert_eq!(snapshot.updated_at_ms, Some(100));
            assert!(!snapshot.refresh_failed);
        }
    }

    #[test]
    fn independent_keys_do_not_share_data_and_restart_is_empty() {
        let cache = UsageCache::default();
        cache.get("repo-one-window-one".into(), report(None), || {
            Ok(report(Some(100)))
        });
        finish_refreshes(&cache);
        let (release, blocked) = mpsc::channel();
        let other = cache.get("repo-one-window-two".into(), report(None), move || {
            blocked.recv_timeout(Duration::from_secs(2)).unwrap();
            Ok(report(Some(200)))
        });
        assert_eq!(other.totals.total_tokens, None);
        release.send(()).unwrap();
        finish_refreshes(&cache);
        assert_eq!(
            cache
                .get("repo-one-window-one".into(), report(None), || panic!())
                .totals
                .total_tokens,
            Some(100)
        );
        assert!(UsageCache::default().0.0.lock().unwrap().entries.is_empty());
    }

    #[test]
    fn refresh_admission_queues_second_scan_without_losing_its_refresh() {
        let cache = UsageCache::default();
        let (release, release_rx) = mpsc::channel();
        let (started_tx, started) = mpsc::channel();
        cache.get("first".into(), report(None), move || {
            started_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            Ok(report(Some(1)))
        });
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        let deferred = cache.get("second".into(), report(None), || Ok(report(Some(2))));
        let snapshot = deferred.coverage.snapshot.unwrap();
        assert!(snapshot.refreshing);
        assert!(!snapshot.refresh_failed);
        // The second list starts in a different order with a new tail.
        // Shared rows keep the first cutoff even across a page boundary.
        let last = ROWS_PER_PAGE * 2;
        cache.collection(
            "range",
            [0; 32],
            (0..=ROWS_PER_PAGE).map(|i| list_window(i, 100)),
        );
        cache.collection(
            "range",
            [0; 32],
            (1..=last).rev().map(|i| list_window(i, 200)),
        );
        // A continuation owes time only to this range and only until
        // the original deadline, even while the worker is occupied.
        let started = Instant::now();
        cache.wait_for_collection("unrelated", started + MAX_WAIT);
        assert!(started.elapsed() < Duration::from_millis(500));
        let started = Instant::now();
        let remaining = Duration::from_millis(25);
        cache.wait_for_collection("range", started + remaining);
        assert!((remaining..Duration::from_millis(500)).contains(&started.elapsed()));
        {
            let state = cache.0.0.lock().unwrap();
            assert_eq!(state.pending.len(), 3);
            assert_eq!(state.entries.len(), 5);
            assert_eq!(
                state.pending.iter().map(Batch::len).sum::<usize>(),
                last + 2
            );
            for page in state.entries.values() {
                assert!(page.rows.len() <= ROWS_PER_PAGE);
                assert!(page.bytes > 0 && page.bytes <= MAX_ENTRY_BYTES);
                assert_eq!(
                    page.bytes,
                    page.rows.values().map(|r| r.bytes).sum::<usize>()
                );
            }
        }
        release.send(()).unwrap();
        finish_refreshes(&cache);
        let rows = cache.collection("range", [0; 32], (0..=last).map(|i| list_window(i, 300)));
        for (i, row) in rows.iter().enumerate() {
            let cutoff = if i <= ROWS_PER_PAGE { 100 } else { 200 };
            assert_eq!(row.total_tokens, Some(cutoff + i as u64));
            let snapshot = row.coverage.snapshot.as_ref().unwrap();
            assert!(!snapshot.refreshing && !snapshot.refresh_failed);
        }
    }

    #[test]
    fn cache_bounds_evict_idle_entries_and_never_evict_active_refreshes() {
        let cache = UsageCache::default();
        for index in 0..=MAX_ENTRIES {
            cache.get(index.to_string(), report(None), || Ok(report(Some(1))));
            finish_refreshes(&cache);
        }
        {
            let mut state = cache.0.0.lock().unwrap();
            let entries = &mut state.entries;
            assert_eq!(entries.len(), MAX_ENTRIES);
            assert!(!entries.values().any(|page| page.rows.contains_key("0")));
            for entry in entries.values_mut().flat_map(|page| page.rows.values_mut()) {
                entry.refreshing = true;
            }
        }
        let full = cache.get("overflow".into(), report(None), || panic!("over capacity"));
        assert_eq!(full.totals.total_tokens, None);
        assert!(full.coverage.snapshot.unwrap().refresh_failed);
        assert_eq!(cache.0.0.lock().unwrap().entries.len(), MAX_ENTRIES);
    }

    #[test]
    fn panic_completes_wait_and_exposes_no_loader_error() {
        let cache = UsageCache::default();
        cache.get("key".into(), report(None), || panic!("fixture panic"));
        cache.wait(None);
        let failed = cache.get("key".into(), report(None), || panic!());
        let json = serde_json::to_string(&failed).unwrap();
        assert!(!json.contains("fixture panic"));
        assert_eq!(
            failed.coverage.snapshot,
            Some(UsageSnapshot {
                updated_at_ms: None,
                refreshing: false,
                refresh_failed: true,
                progress_completed: None,
                progress_total: None,
                progress_stage: None,
            })
        );
    }
    #[test]
    fn oversized_refresh_preserves_last_good_snapshot_and_byte_budget() {
        let cache = UsageCache::default();
        cache.get("key".into(), report(None), || Ok(report(Some(25))));
        finish_refreshes(&cache);
        expire(&cache, "key");
        let (release, blocked) = mpsc::channel();
        cache.get("key".into(), report(None), move || {
            blocked.recv_timeout(Duration::from_secs(3)).unwrap();
            let mut too_large = report(Some(99));
            too_large.display_name = "x".repeat(MAX_ENTRY_BYTES);
            Ok(too_large)
        });
        let started = Instant::now();
        cache.wait(None);
        let elapsed = started.elapsed();
        assert!(
            elapsed >= MAX_WAIT && elapsed < Duration::from_secs(1),
            "{elapsed:?}"
        );
        let pending = cache.get("key".into(), report(None), || panic!("duplicate refresh"));
        assert_eq!(pending.totals.total_tokens, Some(25));
        let snapshot = pending.coverage.snapshot.unwrap();
        assert!(snapshot.refreshing && !snapshot.refresh_failed);

        release.send(()).unwrap();
        finish_refreshes(&cache);
        let kept = cache.get("key".into(), report(None), || panic!("failure cooldown"));
        assert_eq!(kept.totals.total_tokens, Some(25));
        assert!(kept.coverage.snapshot.unwrap().refresh_failed);

        // A pending projection can update loading metadata independently
        // of saved values. That path must not retain an oversized string.
        expire(&cache, "key");
        cache.get("key".into(), report(None), || {
            let mut large = report(Some(99));
            large
                .coverage
                .events
                .insert("api_refresh_pending".into(), 1);
            large.coverage.loading = Some(devcoordinator2_api::results::UsageLoading {
                state: "reading".into(),
                elapsed_ms: 10,
                estimated_remaining_ms: Some(5),
                estimate_samples: 3,
                estimate_basis: Some("x".repeat(MAX_ENTRY_BYTES)),
            });
            Ok(large)
        });
        finish_refreshes(&cache);
        let saved = cache.get("key".into(), report(None), || Ok(report(Some(27))));
        finish_refreshes(&cache);
        assert_eq!(saved.totals.total_tokens, Some(25));
        assert!(
            saved.coverage.loading.is_none(),
            "unaccounted loading metadata"
        );
        let recovered = cache.get("key".into(), report(None), || panic!("duplicate"));
        assert_eq!(recovered.totals.total_tokens, Some(27));

        // Individually small enough, but together larger than one page.
        let oversized = |index| Window {
            load: Box::new(move |_, _| {
                let mut value = report(Some(900));
                value.display_name = "x".repeat(MAX_ENTRY_BYTES / 16);
                Ok(value)
            }),
            ..list_window(index, 100)
        };
        cache.collection("range", [0; 32], [list_window(0, 100), list_window(1, 100)]);
        finish_refreshes(&cache);
        expire(&cache, "list-0");
        expire(&cache, "list-1");
        cache.collection("range", [0; 32], [oversized(0), oversized(1)]);
        finish_refreshes(&cache);
        let rows = cache.collection("range", [0; 32], [list_window(0, 200), list_window(1, 200)]);
        assert_eq!(rows[0].total_tokens, Some(900));
        assert_eq!(rows[1].total_tokens, Some(101));
        assert!(rows[1].coverage.snapshot.as_ref().unwrap().refresh_failed);
        let state = cache.0.0.lock().unwrap();
        assert!(
            state
                .entries
                .values()
                .all(|page| page.bytes <= MAX_ENTRY_BYTES)
        );
        assert!(state.entries.values().map(|e| e.bytes).sum::<usize>() <= MAX_CACHE_BYTES);
    }

    #[test]
    fn pending_reads_are_bounded_and_all_admitted_reads_finish() {
        let cache = UsageCache::default();
        cache.collection("range", [0; 32], [list_window(1, 50)]);
        finish_refreshes(&cache);
        expire(&cache, "list-1");
        let (release, blocked) = mpsc::channel();
        let (started_tx, started) = mpsc::channel();
        cache.get("active".into(), report(None), move || {
            started_tx.send(()).unwrap();
            blocked.recv_timeout(Duration::from_secs(2)).unwrap();
            Ok(report(Some(1)))
        });
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        for i in 0..MAX_PENDING {
            let row = cache.get(format!("queued-{i}"), report(None), || Ok(report(Some(2))));
            assert!(row.coverage.snapshot.unwrap().refreshing);
        }
        let refused = cache.get("overflow".into(), report(None), || panic!("queue overflow"));
        assert!(refused.coverage.snapshot.unwrap().refresh_failed);
        let deferred =
            cache.collection("range", [0; 32], [list_window(0, 100), list_window(1, 100)]);
        let pending = deferred[0].coverage.snapshot.as_ref().unwrap();
        assert!(pending.refreshing && !pending.refresh_failed);
        assert_eq!(deferred[0].total_tokens, None);
        assert_eq!(deferred[1].total_tokens, Some(51));
        let stale = deferred[1].coverage.snapshot.as_ref().unwrap();
        assert!(stale.refreshing && !stale.refresh_failed);
        assert_eq!(stale.updated_at_ms, Some(100));
        assert_eq!(cache.0.0.lock().unwrap().pending.len(), MAX_PENDING);
        release.send(()).unwrap();
        finish_refreshes(&cache);
        cache.collection("range", [0; 32], [list_window(0, 200), list_window(1, 200)]);
        finish_refreshes(&cache);
        let completed =
            cache.collection("range", [0; 32], [list_window(0, 300), list_window(1, 300)]);
        assert_eq!(completed[0].total_tokens, Some(100));
        assert_eq!(completed[1].total_tokens, Some(101));
        // A slow collection can outlast the display freshness interval.
        // The first row must not start another cycle while the tail is fresh.
        expire(&cache, "list-0");
        let warm = cache.collection("range", [0; 32], [list_window(0, 400), list_window(1, 400)]);
        assert_eq!(warm, completed);
        expire(&cache, "list-1");
        let stale = cache.collection("range", [0; 32], [list_window(0, 500), list_window(1, 500)]);
        assert!(
            stale
                .iter()
                .all(|row| row.coverage.snapshot.as_ref().unwrap().refreshing)
        );
        finish_refreshes(&cache);
        let charged = |replacements| {
            let state = cache.0.0.lock().unwrap();
            let mut candidates = 0;
            for page in state.entries.values() {
                let expected = page
                    .rows
                    .values()
                    .map(|entry| {
                        if let CollectionCycle::Ready { bytes, .. } = &entry.cycle {
                            candidates += 1;
                            entry.bytes + bytes
                        } else {
                            entry.bytes
                        }
                    })
                    .sum::<usize>();
                assert_eq!(page.bytes, expected);
                assert!(expected <= MAX_ENTRY_BYTES);
            }
            assert_eq!(candidates, replacements);
        };
        charged(2);
        let next = cache.collection("range", [0; 32], [list_window(0, 600), list_window(1, 600)]);
        charged(0);
        assert_eq!(next[0].total_tokens, Some(500));
        assert_eq!(next[1].total_tokens, Some(501));
        // A previously warm range joins only if it is read again alongside
        // an unfinished range for the same membership. A changed membership
        // must immediately be able to refresh its retained rows.
        let pending = Window {
            load: Box::new(|_, _| {
                let mut row = report(None);
                row.coverage
                    .unavailable_reasons
                    .insert("api_refresh_pending".into(), 1);
                Ok(row)
            }),
            ..list_window(2, 600)
        };
        cache.collection("other", [0; 32], [pending]);
        finish_refreshes(&cache);
        let read = |members| {
            cache.collection("range", members, [list_window(0, 700), list_window(1, 700)])
        };
        assert_eq!(read([0; 32]), next);
        expire(&cache, "list-0");
        expire(&cache, "list-1");
        assert_eq!(read([0; 32]), next);
        assert!(
            read([1; 32])
                .iter()
                .all(|row| row.coverage.snapshot.as_ref().unwrap().refreshing)
        );
        finish_refreshes(&cache);
        for i in 0..MAX_PENDING {
            assert_eq!(
                cache
                    .get(format!("queued-{i}"), report(None), || panic!("duplicate"))
                    .totals
                    .total_tokens,
                Some(2)
            );
        }
    }
}
