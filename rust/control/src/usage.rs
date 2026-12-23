//! Privacy-preserving read-only aggregation of configured Codex usage collectors.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{CStr, OsString};
use std::io::{self, Read};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use devcoordinator2_api::outcomes::OutcomeMeasurement;
use devcoordinator2_api::params::{
    UsageRange, UsageRepositories as UsageRepositoriesParams,
    UsageRepository as UsageRepositoryParams,
};
use devcoordinator2_api::results::{
    CoverageState, MeasuredTime, PhaseTime, ToolFamily, ToolOutcome, UsageActivity,
    UsageActivityTiming, UsageCost, UsageCoverage, UsageLoading, UsageModelCost, UsageOutcome,
    UsageRepositories, UsageRepository, UsageSemantics, UsageSeriesPoint, UsageSnapshot,
    UsageSourceSnapshot, UsageTime, UsageTools, UsageTotals, UsageWorktree, UsageWorktreeScope,
};
use devcoordinator2_api::{ErrorCode, ProtocolError};
#[cfg(test)]
use rusqlite::{Connection, params_from_iter, types::Value as SqlValue};
use time::{format_description::FormatItem, macros::format_description};

use crate::config::{CodexUsageSource, Config};
use crate::database::{Database, DatabaseError, OptionalExtension as _};
use crate::platform::{Clock, HostClock};
use crate::rate_card::RateCardSnapshot;
use crate::repository::Registry;
pub use crate::repository::RepositoryRecord;

#[path = "usage_cost.rs"]
mod cost;
use cost::{CostBuckets, cost_from_buckets, merge_cost_bucket};
#[cfg(test)]
use cost::{RequestTokens, aggregate_cost};

#[path = "usage_cache.rs"]
mod cache;
#[path = "usage_api.rs"]
mod collector_api;
#[cfg(test)]
#[path = "usage_performance.rs"]
mod performance;
#[path = "usage_review.rs"]
mod review;
#[path = "usage_review_aggregate.rs"]
mod review_aggregate;
#[cfg(test)]
#[path = "usage_review_facts.rs"]
mod review_facts;
#[path = "usage_review_math.rs"]
mod review_math;
#[cfg(test)]
#[path = "usage_review_query.rs"]
mod review_query;
#[cfg(test)]
#[path = "usage_review_tests.rs"]
mod review_tests;

const SUPPORTED_TAXONOMY: u32 = 1;

#[derive(Clone)]
enum Projection {
    Full,
    Tokens,
    Collection(collector_api::intervals::CollectionRow),
    Headline,
}

#[derive(Clone, Copy)]
enum TokenBuckets {
    Aggregate,
    Series { width_ms: u64, count: usize },
}

pub(crate) const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
const PROCESS_POLL: Duration = Duration::from_millis(10);
#[cfg(test)]
const SQLITE_VARIABLE_CHUNK: usize = 20_000;
const PHASES: &[&str] = &[
    "planning",
    "implementation",
    "testing",
    "deployment",
    "reporting",
    "unattributed",
];
const TOKEN_CATEGORIES: &[(&str, TokenField)] = &[
    ("total_tokens", TokenField::Total),
    ("input_tokens", TokenField::Input),
    (
        "input_tokens_details.cached_tokens",
        TokenField::CachedInput,
    ),
    ("output_tokens", TokenField::Output),
    (
        "output_tokens_details.reasoning_tokens",
        TokenField::Reasoning,
    ),
    (
        "input_tokens_details.cache_write_tokens",
        TokenField::CacheWrite,
    ),
];
const TIMESTAMP_FORMAT: &[FormatItem<'static>] =
    format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z");

/// A source is fresh when its v2 manifest is present. The existence check is
/// deliberately metadata-only; it never opens the retired SQLite database.
fn has_usage_v2_manifest(source: &CodexUsageSource) -> bool {
    source
        .codex_home
        .join("usage-v2/manifest.json")
        .metadata()
        .is_ok_and(|metadata| metadata.is_file())
}

#[derive(Clone)]
pub struct UsageService {
    registry: Registry,
    usage: CodexUsage,
}

#[derive(Clone)]
pub struct CodexUsage {
    config: Arc<Config>,
    authority: Database,
    clock: Arc<dyn Clock>,
    cache: cache::UsageCache,
    api: collector_api::CollectorApi,
    binding_failures: Arc<Mutex<BTreeSet<(u32, String)>>>,
}

#[derive(Clone)]
pub(crate) struct WorktreeSelection {
    scope: UsageWorktreeScope,
    paths: Option<Vec<PathBuf>>,
}

impl WorktreeSelection {
    // Registration identifies a choice, not a checkout incarnation. A replacement
    // can keep its path and registry ID. These private metadata stamps invalidate
    // display entries only. The producer still supplies every accounting key.
    fn display_revision(
        &self,
        repository: &RepositoryRecord,
        sources: &[CodexUsageSource],
    ) -> String {
        if (self.paths.is_none() && self.scope.include_unassigned)
            || sources.iter().all(|source| source.api_socket.is_none())
        {
            return String::new();
        }
        use sha2::Digest;
        use std::os::unix::fs::MetadataExt;
        let mut digest = sha2::Sha256::new();
        let mut stamp = |path: &Path, changes: bool| {
            let metadata = path.symlink_metadata().ok().map(|m| {
                (
                    m.dev(),
                    m.ino(),
                    m.created().ok(),
                    (changes || m.is_file()).then(|| m.modified().ok()),
                )
            });
            digest.update(format!("{path:?}:{metadata:?}"));
        };
        stamp(&repository.root_path.join(".git"), false);
        stamp(&repository.root_path.join(".git/worktrees"), true);
        for path in self.paths.iter().flatten() {
            stamp(path, false);
            stamp(&path.join(".git"), false);
        }
        for source in sources {
            if let Some(socket) = &source.api_socket {
                stamp(socket, false);
            }
        }
        digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

#[derive(Clone, Copy, Debug)]
enum TokenField {
    Total,
    Input,
    CachedInput,
    Output,
    Reasoning,
    CacheWrite,
}

#[derive(Default)]
struct SourceReport {
    counts_deferred: bool,
    worktree_attribution: bool,
    // A compact fallback belongs to the same source as its pending detail.
    pending_detail: bool,
    loading: Option<UsageLoading>,
    source_snapshot: Option<devcoordinator2_api::results::UsageSourceSnapshot>,
    supplied_cost: Option<UsageCost>,
    supplied_activity_costs: BTreeMap<(String, String), UsageCost>,
    activity_timing: BTreeMap<(String, String), UsageActivityTiming>,
    activity_retries: BTreeMap<(String, String), Option<u64>>,
    activity_rework: BTreeMap<(String, String), Option<u64>>,
    snapshot: Option<devcoordinator2_api::results::UsageSnapshot>,
    supplied_request_ms: Option<u64>,
    supplied_phase_ms: BTreeMap<String, u64>,
    supplied_execution_wall: Option<MeasuredTime>,
    supplied_agent_active: Option<MeasuredTime>,
    database_schema: u32,
    taxonomy_version: u32,
    evidence: bool,
    freshest_at_ms: Option<u64>,
    // Wide accumulation retains signed net components and the full u64
    // provider total without narrowing either measurement prematurely.
    tokens: BTreeMap<String, i128>,
    unavailable_tokens: BTreeSet<String>,
    token_observations: BTreeMap<String, u64>,
    phase_series: Vec<BTreeMap<String, u64>>,
    token_buckets_observed: Vec<bool>,
    bucket_coverage: Vec<CoverageState>,
    activities: BTreeMap<(String, String), u64>,
    activity_operations: BTreeMap<(String, String), u64>,
    activity_provenance: BTreeMap<(String, String, String), u64>,
    operation_count: u64,
    model_request_count: u64,
    tool_count: u64,
    tool_outcomes: BTreeMap<String, u64>,
    tool_families: BTreeMap<String, u64>,
    coverage_events: BTreeMap<String, u64>,
    request_intervals: Vec<(u64, u64)>,
    execution_intervals: Vec<(u64, u64)>,
    agent_intervals: BTreeMap<String, Vec<(u64, u64)>>,
    phase_intervals: BTreeMap<String, Vec<(u64, u64)>>,
    request_unknown: u64,
    execution_unknown: u64,
    agent_unknown: u64,
    phase_unknown: BTreeMap<String, u64>,
    activity_costs: BTreeMap<(String, String), CostBuckets>,
    outcome_costs: BTreeMap<String, CostBuckets>,
}

// Active agent time is additive across collectors. Two positive elapsed
// or wait unions can overlap, so their larger value is only a lower bound.
fn merge_activity_timing(total: &mut UsageActivityTiming, other: &UsageActivityTiming) {
    let merge = |left: &mut OutcomeMeasurement, right: &OutcomeMeasurement, additive: bool| {
        let overlap = !additive && left.measured > 0 && right.measured > 0;
        let value = if additive {
            left.measured.checked_add(right.measured)
        } else {
            Some(left.measured.max(right.measured))
        };
        left.unknown = left
            .unknown
            .saturating_add(right.unknown)
            .max(u64::from(overlap || value.is_none()));
        left.exact =
            value.filter(|_| left.exact.is_some() && right.exact.is_some() && left.unknown == 0);
        left.measured = value.unwrap_or(u64::MAX);
    };
    merge(&mut total.active_agent_ms, &other.active_agent_ms, true);
    merge(
        &mut total.elapsed_execution_ms,
        &other.elapsed_execution_ms,
        false,
    );
    merge(&mut total.recorded_wait_ms, &other.recorded_wait_ms, false);
    merge_counts(&mut total.unknown_reasons, &other.unknown_reasons);
}

#[derive(Default)]
#[cfg(test)]
struct CachedCostAggregate {
    values: BTreeMap<String, u64>,
    observations: u64,
    unknown_observations: u64,
    latest_at_ms: u64,
}

#[derive(Clone)]
#[cfg(test)]
struct Operation {
    id: String,
    kind: String,
    #[allow(dead_code)] // Historical SQL conformance fixture metadata.
    agent_id: Option<String>,
    started_at_ms: u64,
    #[allow(dead_code)] // Historical SQL conformance fixture metadata.
    finished_at_ms: Option<u64>,
    phase: String,
    activity: String,
    #[allow(dead_code)] // Historical SQL conformance fixture metadata.
    activity_state: String,
    provenance: String,
    terminal_event: Option<String>,
    tool_family: Option<String>,
    provider_kind: Option<String>,
    model: Option<String>,
    #[allow(dead_code)] // Historical SQL conformance fixture metadata.
    outcome_id: Option<String>,
}

impl UsageService {
    pub(crate) fn binding_failed(&self, uid: u32, repository: String) {
        if let Ok(mut failures) = self.usage.binding_failures.lock() {
            failures.insert((uid, repository));
        }
    }

    #[cfg(test)]
    pub(crate) fn binding_capture_failed(&self, uid: u32, repository: &str) -> bool {
        self.usage.binding_capture_failed(uid, repository)
    }

    pub fn new(config: Config, database: Database, registry: Registry) -> Self {
        Self::with_clock(config, database, registry, Arc::new(HostClock))
    }

    pub fn with_clock(
        config: Config,
        database: Database,
        registry: Registry,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            registry,
            usage: CodexUsage::with_clock(config, database, clock),
        }
    }

    pub fn usage(&self) -> &CodexUsage {
        &self.usage
    }

    #[cfg(test)]
    pub(crate) fn expire_collector_cache(&self) {
        self.usage.api.expire();
    }

    #[cfg(test)]
    pub(crate) fn wait_for_collector_refresh(&self, deadline: Instant) -> bool {
        self.usage.api.wait_until_idle(deadline)
    }

    #[cfg(test)]
    pub(crate) fn wait_for_display_refresh(&self, deadline: Instant) -> bool {
        self.usage.cache.wait_until_idle(deadline)
    }

    pub fn repositories(
        &self,
        params: UsageRepositoriesParams,
    ) -> Result<UsageRepositories, ProtocolError> {
        // Charge registry and cache work to the same foreground budget.
        let deadline = params
            .wait_for_refresh
            .then(|| Instant::now() + cache::MAX_WAIT);
        self.usage.repositories_until(
            &self.registry.active_repository_roots()?,
            params.range,
            deadline,
        )
    }

    pub fn repository(
        &self,
        params: UsageRepositoryParams,
    ) -> Result<UsageRepository, ProtocolError> {
        let repository = self
            .registry
            .active_repository_roots()?
            .into_iter()
            .find(|record| record.repository_id == params.repository_id)
            .ok_or_else(|| {
                ProtocolError::new(ErrorCode::RepositoryNotFound, "no registered repository")
            })?;
        let now_ms = self.usage.now_ms()?;
        let selection = self.usage.resolve_worktree_selection(
            &repository,
            params.worktree_ids.as_deref(),
            params.include_unassigned,
        )?;
        // Clear excludes both registered worktrees and unassigned history.
        // Preserve the validated scope and chart window, without scheduling
        // a source read or waiting on an unrelated refresh for this repository.
        if matches!(params.worktree_ids.as_deref(), Some([])) && !params.include_unassigned {
            let (start, _, bucket, count) = usage_window(&params.range, now_ms);
            let mut empty = combine(
                &repository,
                params.range,
                now_ms,
                start,
                bucket,
                count,
                &[],
                BTreeMap::new(),
                None,
                self.usage.config.codex_usage_sources.len(),
            );
            empty.coverage.state = CoverageState::Unobserved;
            empty.totals.cost.processing_tier = "unknown".into();
            empty.worktree_scope = Some(selection.scope);
            return Ok(empty);
        }
        // Usage-v2 supplies the full report on the chart's token read. Keep
        // the initial read and its continuation on the same display entry so
        // a moving clock cannot start a second rich query at a later cutoff.
        let read = || {
            self.usage.repository_projection(
                &repository,
                params.range.clone(),
                Projection::Tokens,
                Some(selection.clone()),
            )
        };
        let mut report = read()?;
        let cold_default = params.worktree_ids.is_none()
            && params.include_unassigned
            && self
                .usage
                .config
                .codex_usage_sources
                .iter()
                .any(|s| s.api_socket.is_some())
            && report
                .coverage
                .snapshot
                .as_ref()
                .is_some_and(|s| s.updated_at_ms.is_none() && s.refreshing);
        if params.wait_for_refresh || cold_default {
            self.usage.wait_for_refresh(Some(&repository.repository_id));
            report = read()?;
        }
        // A shared chart can predate registration changes or lack a selector.
        // Only a verified response for the exact selection enables these rows.
        let mut scope = selection.scope;
        scope.attribution_available = report
            .worktree_scope
            .is_some_and(|s| s.attribution_available);
        if scope.attribution_available
            && let Some(ids) = &scope.selected_worktree_ids
        {
            for row in &mut scope.worktrees {
                row.available = ids.binary_search(&row.worktree_id).is_ok();
            }
        }
        report.worktree_scope = Some(scope);
        self.attach_outcome_titles(&mut report)?;
        Ok(report)
    }

    fn attach_outcome_titles(&self, report: &mut UsageRepository) -> Result<(), ProtocolError> {
        if report.outcomes.is_empty() {
            return Ok(());
        }
        let ids = serde_json::to_string(
            &report
                .outcomes
                .iter()
                .map(|outcome| outcome.outcome_id.clone())
                .collect::<Vec<_>>(),
        )
        .map_err(|_| ProtocolError::new(ErrorCode::InternalError, "cannot encode outcome ids"))?;
        let repository_id = report.repository_id.clone();
        let titles = self
            .usage
            .authority
            .read(move |connection| {
                let mut statement = connection.prepare(
                    "SELECT task_id,title FROM tasks WHERE repository_id=$1 AND task_id IN (SELECT jsonb_array_elements_text($2::jsonb))",
                )?;
                let rows = statement
                    .query_map(crate::database::params![repository_id, ids], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<Result<BTreeMap<_, _>, _>>()?;
                Ok(rows)
            })
            .map_err(database_error)?;
        for outcome in &mut report.outcomes {
            outcome.title = titles.get(&outcome.outcome_id).cloned();
        }
        Ok(())
    }

    pub(crate) fn review_window(
        &self,
        repository: &RepositoryRecord,
        workstream: Option<&str>,
        start_ms: u64,
        end_ms: u64,
        deadline: Instant,
    ) -> Result<devcoordinator2_api::review::ReviewUsage, ProtocolError> {
        self.usage
            .review_measurements(repository, workstream, start_ms, end_ms, deadline)
    }

    pub(crate) fn performance_window(
        &self,
        repository: &RepositoryRecord,
        workstream: Option<&str>,
        start: u64,
        end: u64,
        deadline: Instant,
    ) -> Result<devcoordinator2_api::review::ReviewUsage, ProtocolError> {
        self.usage.measurements(
            repository,
            workstream,
            start,
            end,
            deadline,
            review::Projection::Tokens,
        )
    }

    pub(crate) fn performance_tokens(
        &self,
        repository: &RepositoryRecord,
        start: u64,
        end: u64,
        now: u64,
    ) -> Result<UsageRepository, ProtocolError> {
        let rate_cards = self.usage.rate_cards()?;
        self.usage.repository_window(
            repository,
            UsageRange::Hours24,
            now,
            start,
            end,
            end - start,
            1,
            true,
            Some(Instant::now() + collector_api::API_BUDGET),
            Projection::Headline,
            &rate_cards,
            None,
        )
    }
}

// This identifier is only for coordinating the display interval of concurrent
// ranges. Repository measurements still require their own exact display keys.
fn collection_membership(
    repositories: &[RepositoryRecord],
    now_ms: u64,
    revision: u64,
) -> [u8; 32] {
    use sha2::Digest;
    let mut members = repositories.iter().collect::<Vec<_>>();
    members.sort_unstable_by_key(|r| &r.repository_id);
    let mut digest = sha2::Sha256::new();
    digest.update(revision.to_le_bytes());
    // The shortest list bucket is an hour. Never join a previous UTC bucket.
    digest.update(usage_window(&UsageRange::Hours24, now_ms).0.to_le_bytes());
    for member in members {
        for field in [
            member.repository_id.as_bytes(),
            member.root_path.as_os_str().as_encoded_bytes(),
        ] {
            digest.update(field.len().to_le_bytes());
            digest.update(field);
        }
    }
    digest.finalize().into()
}

impl CodexUsage {
    pub(crate) fn binding_capture_failed(&self, uid: u32, repository: &str) -> bool {
        self.binding_failures.lock().map_or(true, |failures| {
            failures.contains(&(uid, repository.to_owned()))
        })
    }

    pub fn new(config: Config, authority: Database) -> Self {
        Self::with_clock(config, authority, Arc::new(HostClock))
    }
    pub fn with_clock(config: Config, authority: Database, clock: Arc<dyn Clock>) -> Self {
        Self {
            config: Arc::new(config),
            authority,
            clock,
            cache: cache::UsageCache::default(),
            api: collector_api::CollectorApi::default(),
            binding_failures: Arc::new(Mutex::new(BTreeSet::new())),
        }
    }
    pub fn repositories(
        &self,
        repositories: &[RepositoryRecord],
        range: UsageRange,
    ) -> Result<UsageRepositories, ProtocolError> {
        self.repositories_until(repositories, range, None)
    }

    fn repositories_until(
        &self,
        repositories: &[RepositoryRecord],
        range: UsageRange,
        deadline: Option<Instant>,
    ) -> Result<UsageRepositories, ProtocolError> {
        // Use the display cache from the first read through the last
        // continuation. A synchronous per-row rich preflight would repeat
        // completed work and could never warm more than the inner cache.
        let now_ms = self.now_ms()?;
        let (start, end, width, count) = usage_window(&range, now_ms);
        let rates = Arc::new(self.rate_cards()?);
        let scope = format!("{}:{start}:rate-{}", range_name(&range), rates.revision);
        let membership = collection_membership(repositories, now_ms, rates.revision);
        let read = || {
            let views = Arc::new(collector_api::intervals::CollectionViews::default());
            let windows = repositories.iter().map(|repository| {
                self.display_window(
                    repository,
                    range.clone(),
                    now_ms,
                    start,
                    end,
                    width * count as u64,
                    1,
                    true,
                    Projection::Collection(collector_api::intervals::CollectionRow::new(
                        views.clone(),
                    )),
                    rates.clone(),
                    None,
                )
            });
            self.cache.collection(&scope, membership, windows)
        };
        let mut rows = read();
        // A producer publication backlog can survive a successful list
        // read. Wait only for this list's actual queued or running work.
        if let Some(deadline) = deadline
            && Instant::now() < deadline
            && rows.iter().any(|row| {
                row.coverage.snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot.progress_stage.as_deref() == Some("cache_refresh")
                })
            })
        {
            self.cache.wait_for_collection(&scope, deadline);
            rows = read();
        }
        Ok(UsageRepositories {
            range,
            generated_at_ms: now_ms,
            repositories: rows,
        })
    }

    pub fn wait_for_refresh(&self, repository_id: Option<&str>) {
        self.cache.wait(repository_id);
    }

    pub fn repository(
        &self,
        repository: &RepositoryRecord,
        range: UsageRange,
    ) -> Result<UsageRepository, ProtocolError> {
        // Detail pages promise token components and API-equivalent cost. The
        // bounded cache keeps this indexed projection off the request path.
        self.repository_projection(repository, range, Projection::Tokens, None)
    }

    pub fn repository_tokens(
        &self,
        repository: &RepositoryRecord,
        range: UsageRange,
    ) -> Result<UsageRepository, ProtocolError> {
        self.repository_projection(repository, range, Projection::Tokens, None)
    }

    fn repository_projection(
        &self,
        repository: &RepositoryRecord,
        range: UsageRange,
        projection: Projection,
        selection: Option<WorktreeSelection>,
    ) -> Result<UsageRepository, ProtocolError> {
        let now_ms = self.now_ms()?;
        let rate_cards = self.rate_cards()?;
        let (start, end, bucket, count) = usage_window(&range, now_ms);
        Ok(self.cache.one(self.display_window(
            repository,
            range,
            now_ms,
            start,
            end,
            bucket,
            count,
            true,
            projection,
            Arc::new(rate_cards),
            selection,
        )))
    }

    pub fn repository_at(
        &self,
        repository: &RepositoryRecord,
        range: UsageRange,
        now_ms: u64,
    ) -> Result<UsageRepository, ProtocolError> {
        let (start, end, bucket, count) = usage_window(&range, now_ms);
        let rate_cards = self.rate_cards()?;
        self.repository_window(
            repository,
            range,
            now_ms,
            start,
            end,
            bucket,
            count,
            true,
            None,
            Projection::Full,
            &rate_cards,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn repository_buckets(
        &self,
        repository: &RepositoryRecord,
        range: UsageRange,
        bucket_ms: u64,
        bucket_count: usize,
        now_ms: u64,
        aligned_end_ms: u64,
        resolve_missing: bool,
    ) -> Result<UsageRepository, ProtocolError> {
        if bucket_ms < 60_000
            || !(1..=400).contains(&bucket_count)
            || aligned_end_ms < now_ms
            || aligned_end_ms.saturating_sub(now_ms) >= bucket_ms
        {
            return Err(ProtocolError::new(
                ErrorCode::ParamsInvalid,
                "invalid Codex usage bucket window",
            ));
        }
        let start = aligned_end_ms.saturating_sub(
            bucket_ms.saturating_mul(u64::try_from(bucket_count).unwrap_or(u64::MAX)),
        );
        // A chart matching Usage can reuse its rich read, including the
        // original cutoff. Progress spans a second comparison period, and
        // needs only the measured token series for that wider window.
        let (usage_start, _, width, count) = usage_window(&range, now_ms);
        let projection = if (start, bucket_ms, bucket_count) == (usage_start, width, count) {
            Projection::Tokens
        } else {
            Projection::Headline
        };
        let rate_cards = self.rate_cards()?;
        Ok(self.cache.one(self.display_window(
            repository,
            range,
            now_ms,
            start,
            now_ms,
            bucket_ms,
            bucket_count,
            resolve_missing,
            projection,
            Arc::new(rate_cards),
            None,
        )))
    }

    #[allow(clippy::too_many_arguments)]
    fn display_window(
        &self,
        repository: &RepositoryRecord,
        range: UsageRange,
        now_ms: u64,
        start_ms: u64,
        end_ms: u64,
        bucket_ms: u64,
        bucket_count: usize,
        resolve_missing: bool,
        projection: Projection,
        rate_cards: Arc<RateCardSnapshot>,
        selection: Option<WorktreeSelection>,
    ) -> cache::Window {
        // A single-bucket Performance window has exact end semantics. Live
        // chart snapshots are reusable within their fixed UTC bucket window.
        let end_key = if bucket_count == 1 && !matches!(projection, Projection::Collection(_)) {
            end_ms
        } else {
            0
        };
        let label = match &projection {
            Projection::Full => "Full",
            Projection::Tokens => "Tokens",
            Projection::Collection(_) => "Collection",
            Projection::Headline => "Headline",
        };
        let revision = selection
            .as_ref()
            .map(|selection| {
                selection.display_revision(repository, &self.config.codex_usage_sources)
            })
            .unwrap_or_default();
        let key = format!(
            "{}:{:?}:{}:{start_ms}:{end_key}:{bucket_ms}:{bucket_count}:{label}:scope-{:?}:unassigned-{}:rate-{}:checkout-{revision}",
            repository.repository_id,
            repository.root_path,
            range_name(&range),
            selection
                .as_ref()
                .and_then(|selection| selection.scope.selected_worktree_ids.as_ref()),
            selection
                .as_ref()
                .is_none_or(|selection| selection.scope.include_unassigned),
            rate_cards.revision
        );
        let mut empty = combine(
            repository,
            range.clone(),
            now_ms,
            start_ms,
            bucket_ms,
            bucket_count,
            &[],
            BTreeMap::new(),
            None,
            self.config.codex_usage_sources.len(),
        );
        if let Some(selection) = &selection {
            empty.worktree_scope = Some(selection.scope.clone());
        }
        let progress = self
            .config
            .codex_usage_sources
            .iter()
            .filter_map(source_progress)
            .collect::<Vec<_>>();
        if !progress.is_empty() {
            let completed = progress
                .iter()
                .filter_map(|snapshot| snapshot.progress_completed)
                .sum::<u64>();
            let total = progress
                .iter()
                .filter_map(|snapshot| snapshot.progress_total)
                .sum::<u64>();
            empty.coverage.snapshot = Some(UsageSnapshot {
                updated_at_ms: None,
                refreshing: completed < total,
                refresh_failed: false,
                progress_completed: Some(completed),
                progress_total: Some(total),
                progress_stage: progress
                    .iter()
                    .find_map(|snapshot| snapshot.progress_stage.clone()),
            });
        }
        let usage = self.clone();
        let repository = repository.clone();
        let prepare = matches!(projection, Projection::Collection(_)).then(|| {
            let usage = usage.clone();
            let repository = repository.clone();
            Box::new(move |row: collector_api::intervals::CollectionRow| {
                row.prepare(&usage, &repository);
            }) as cache::Prepare
        });
        cache::Window {
            key,
            cutoff_ms: end_ms,
            empty,
            projection,
            prepare,
            load: Box::new(move |cutoff_ms, projection| {
                // Resolve only the requested checkouts, inside the existing
                // background loader. Never probe every registered path.
                if let Some(selected) = &selection
                    && selected
                        .paths
                        .as_ref()
                        .is_some_and(|paths| !paths.is_empty())
                {
                    let current = usage.resolve_worktree_selection(
                        &repository,
                        selected.scope.selected_worktree_ids.as_deref(),
                        selected.scope.include_unassigned,
                    )?;
                    if current.paths != selected.paths
                        || current.display_revision(&repository, &usage.config.codex_usage_sources)
                            != revision
                    {
                        return Err(source_error("worktree_mapping_unavailable"));
                    }
                }
                usage.repository_window(
                    &repository,
                    range,
                    now_ms,
                    start_ms,
                    cutoff_ms,
                    bucket_ms,
                    bucket_count,
                    resolve_missing,
                    None,
                    projection,
                    &rate_cards,
                    selection,
                )
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn repository_window(
        &self,
        repository: &RepositoryRecord,
        range: UsageRange,
        now_ms: u64,
        start_ms: u64,
        end_ms: u64,
        bucket_ms: u64,
        bucket_count: usize,
        resolve_missing: bool,
        deadline: Option<Instant>,
        projection: Projection,
        rate_cards: &RateCardSnapshot,
        selection: Option<WorktreeSelection>,
    ) -> Result<UsageRepository, ProtocolError> {
        let mut reports = Vec::new();
        let mut failures = BTreeMap::new();
        let mut detail_unavailable = 0;
        let mut loading = None;
        let mut progress = Vec::new();
        let source_deadline = deadline.unwrap_or_else(|| Instant::now() + QUERY_TIMEOUT);
        let mapping_deadline = source_deadline.min(Instant::now() + Duration::from_secs(5));
        let include_unassigned = selection
            .as_ref()
            .is_none_or(|s| s.scope.include_unassigned);
        let paths = selection.as_ref().and_then(|s| s.paths.as_deref());
        let deadline = Some(source_deadline);
        for (index, source) in self.config.codex_usage_sources.iter().enumerate() {
            let source_snapshot = source_progress(source);
            let source_indexing = source_snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.refreshing);
            if let Some(snapshot) = source_snapshot {
                progress.push(snapshot);
            }
            // A cold producer owns the canonical SQLite backfill. Reading its
            // raw tables here can hold a WAL snapshot for minutes (or longer),
            // which prevents the producer from committing the next derived
            // page. Keep the fast response truthful and let the producer finish
            // its indexed cache before scheduling a fallback scan.
            if source_indexing {
                increment(&mut failures, "indexing");
                continue;
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                increment(&mut failures, "query_budget_exhausted");
                continue;
            }
            let keys = || {
                if let Some(paths) = paths
                    && !paths.is_empty()
                {
                    if !has_usage_v2_manifest(source) {
                        return Err(source_error("legacy_source_unsupported"));
                    }
                    let (key, keys) = collector_api::checkout_identities(
                        source,
                        &repository.root_path,
                        paths,
                        mapping_deadline,
                    )
                    .map_err(source_error)?;
                    self.save_repository_link(source.uid, repository, &key)?;
                    return Ok((key, Some(keys)));
                }
                let prepared = match &projection {
                    Projection::Collection(row) => row.key(index, source),
                    _ => None,
                };
                let key = prepared.unwrap_or_else(|| {
                    self.repository_key_until(
                        source,
                        repository,
                        now_ms,
                        resolve_missing,
                        source_deadline,
                    )
                })?;
                Ok((key, paths.map(|_| Vec::new())))
            };
            match keys() {
                Ok((key, selected)) => {
                    let selected_keys = selected.as_deref();
                    match self.read_source(
                        source,
                        &key,
                        start_ms,
                        end_ms,
                        bucket_ms,
                        bucket_count,
                        deadline,
                        &projection,
                        &rate_cards.cards,
                        selected_keys,
                        include_unassigned,
                    ) {
                        Ok(report) => reports.push((source.uid, report)),
                        Err(reason) => {
                            if collector_api::is_pending(&reason) {
                                let candidate = if matches!(
                                    projection,
                                    Projection::Headline | Projection::Collection(_)
                                ) {
                                    self.api.headline_loading_for(
                                        source,
                                        Some(&key),
                                        selected_keys,
                                        include_unassigned,
                                        start_ms,
                                        end_ms,
                                    )
                                } else {
                                    self.api.loading_for(
                                        source,
                                        Some(&key),
                                        selected_keys,
                                        include_unassigned,
                                        None,
                                        &[],
                                        start_ms,
                                        end_ms,
                                    )
                                };
                                merge_loading(&mut loading, candidate);
                            }
                            // A headline may stand in for delayed detail only
                            // at the same scope and original cutoff.
                            if matches!(projection, Projection::Tokens)
                                && selection.is_some()
                                && (collector_api::is_pending(&reason)
                                    || reason == "api_source_unavailable")
                                && let Some(mut headline) = self.api.detail_headline(
                                    source,
                                    &key,
                                    selected_keys,
                                    include_unassigned,
                                    start_ms,
                                    end_ms,
                                    TokenBuckets::Series {
                                        width_ms: bucket_ms,
                                        count: bucket_count,
                                    },
                                    source_deadline,
                                )
                            {
                                headline.pending_detail = collector_api::is_pending(&reason);
                                if let Some(snapshot) = &mut headline.snapshot {
                                    snapshot.refresh_failed |= !headline.pending_detail;
                                }
                                reports.push((source.uid, headline));
                                detail_unavailable += 1;
                            }
                            increment(&mut failures, &reason)
                        }
                    }
                }
                Err(error) => increment(&mut failures, &error.message),
            }
        }
        let mut report = combine(
            repository,
            range,
            now_ms,
            start_ms,
            bucket_ms,
            bucket_count,
            &reports,
            failures,
            loading,
            self.config.codex_usage_sources.len(),
        );
        if detail_unavailable > 0 {
            // This labels the sources that supplied only tokens. The original
            // error already counts each unavailable cost source exactly once.
            report
                .coverage
                .unavailable_reasons
                .insert("detail_unavailable".into(), detail_unavailable);
        }
        if let Some(mut selection) = selection {
            selection.scope.attribution_available = reports
                .iter()
                .any(|(_, source)| source.worktree_attribution);
            report.worktree_scope = Some(selection.scope);
        }
        if !progress.is_empty() {
            let completed = progress
                .iter()
                .filter_map(|snapshot| snapshot.progress_completed)
                .sum::<u64>();
            let total = progress
                .iter()
                .filter_map(|snapshot| snapshot.progress_total)
                .sum::<u64>();
            let stage = progress
                .iter()
                .find_map(|snapshot| snapshot.progress_stage.clone());
            let mut snapshot = report.coverage.snapshot.take().unwrap_or(UsageSnapshot {
                updated_at_ms: None,
                refreshing: false,
                refresh_failed: false,
                progress_completed: None,
                progress_total: None,
                progress_stage: None,
            });
            snapshot.progress_completed = Some(completed);
            snapshot.progress_total = Some(total);
            snapshot.progress_stage = stage;
            snapshot.refreshing |= completed < total;
            report.coverage.snapshot = Some(snapshot);
        }
        Ok(report)
    }

    fn repository_key(
        &self,
        source: &CodexUsageSource,
        repository: &RepositoryRecord,
        now_ms: u64,
        resolve_missing: bool,
    ) -> Result<String, ProtocolError> {
        self.repository_key_until(
            source,
            repository,
            now_ms,
            resolve_missing,
            Instant::now() + collector_api::API_BUDGET,
        )
    }

    fn repository_key_until(
        &self,
        source: &CodexUsageSource,
        repository: &RepositoryRecord,
        _now_ms: u64,
        resolve_missing: bool,
        deadline: Instant,
    ) -> Result<String, ProtocolError> {
        self.repository_proof(source, repository, resolve_missing, deadline)
            .map(|(key, _)| key)
    }

    fn repository_proof(
        &self,
        source: &CodexUsageSource,
        repository: &RepositoryRecord,
        resolve_missing: bool,
        deadline: Instant,
    ) -> Result<(String, Instant), ProtocolError> {
        if !has_usage_v2_manifest(source) {
            return Err(source_error("legacy_source_unsupported"));
        }
        self.api
            .verified_repository_key(source, repository, resolve_missing, deadline, |key| {
                self.save_repository_link(source.uid, repository, key)
            })
    }

    fn save_repository_link(
        &self,
        uid: u32,
        repository: &RepositoryRecord,
        key: &str,
    ) -> Result<(), ProtocolError> {
        let repository_id = repository.repository_id.clone();
        let cached = self.authority.read(move |connection| {
            connection.query_row(
                "SELECT codex_repository_id FROM codex_usage_repository_links
                 WHERE source_uid=$1 AND repository_id=$2 AND source_schema=3 AND taxonomy_version=1",
                crate::database::params![uid,repository_id], |row| row.get::<_,String>(0)
            ).optional().map_err(DatabaseError::from)
        }).map_err(database_error)?;
        if cached.as_deref() == Some(key) {
            return Ok(());
        }
        let resolved_at = self.timestamp()?;
        let repository_id = repository.repository_id.clone();
        // A relocation can finish while the identity RPC is in flight.
        // Never let an old request replace the new root's link.
        let root = repository.root_path.to_string_lossy();
        let changed = self.authority.transaction(|tx| {
            Ok(tx.execute(
                "INSERT INTO codex_usage_repository_links(source_uid,repository_id,codex_repository_id,source_schema,taxonomy_version,resolved_at)
                 SELECT $1,repository_id,$3,3,1,$4 FROM repositories WHERE repository_id=$2 AND root_path=$5
                 ON CONFLICT(source_uid,repository_id) DO UPDATE SET codex_repository_id=EXCLUDED.codex_repository_id,source_schema=3,taxonomy_version=1,resolved_at=EXCLUDED.resolved_at",
                crate::database::params![uid,repository_id,key,resolved_at,root.as_ref()],
            )?)
        }).map_err(database_error)?;
        if changed == 0 {
            return Err(source_error("mapping_unavailable"));
        }
        Ok(())
    }

    fn resolve_worktree_selection(
        &self,
        repository: &RepositoryRecord,
        requested: Option<&[String]>,
        include_unassigned: bool,
    ) -> Result<WorktreeSelection, ProtocolError> {
        let repository_id = repository.repository_id.clone();
        let rows = self
            .authority
            .read(move |connection| {
                let mut query = connection.prepare(
                    "SELECT worktree_id,worktree_path FROM worktrees WHERE repository_id=$1 ORDER BY rowid",
                )?;
                query
                    .query_map([repository_id], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(DatabaseError::from)
            })
            .map_err(database_error)?;
        let mut rows = rows
            .into_iter()
            .map(|(id, path)| (id, PathBuf::from(path)))
            .collect::<Vec<_>>();
        rows.sort_by(|left, right| {
            let left_root = left.1 == repository.root_path;
            let right_root = right.1 == repository.root_path;
            right_root
                .cmp(&left_root)
                .then_with(|| left.0.cmp(&right.0))
        });

        let requested_set = requested.map(|ids| ids.iter().cloned().collect::<BTreeSet<_>>());
        let paths = if let Some(ids) = &requested_set {
            if ids.len() > 1024 {
                return Err(ProtocolError::new(
                    ErrorCode::ParamsInvalid,
                    "select at most 1024 worktrees",
                ));
            }
            let paths = rows
                .iter()
                .filter(|(id, _)| ids.contains(id))
                .map(|(_, p)| p.clone())
                .collect::<Vec<_>>();
            if paths.len() != ids.len() {
                return Err(ProtocolError::new(
                    ErrorCode::ParamsInvalid,
                    "usage worktree is not registered for this repository",
                ));
            }
            Some(paths)
        } else {
            None
        };
        let mut labels = rows
            .iter()
            .map(|(id, path)| {
                let basename = path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .filter(|value| !value.is_empty())
                    .unwrap_or("repository")
                    .to_owned();
                (id.clone(), basename)
            })
            .collect::<BTreeMap<_, _>>();
        if labels.values().collect::<BTreeSet<_>>().len() != labels.len() {
            for (id, path) in &rows {
                let base = labels
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| "repository".into());
                let parent = path
                    .parent()
                    .and_then(|value| value.file_name())
                    .and_then(|value| value.to_str())
                    .filter(|value| !value.is_empty())
                    .unwrap_or("root");
                labels.insert(id.clone(), format!("{parent}/{base}"));
            }
        }
        let worktrees = rows
            .into_iter()
            .map(|(id, _)| UsageWorktree {
                label: labels.remove(&id).unwrap_or_else(|| "repository".into()),
                worktree_id: id,
                available: false,
            })
            .collect();

        Ok(WorktreeSelection {
            scope: UsageWorktreeScope {
                worktrees,
                selected_worktree_ids: requested_set.map(|ids| ids.into_iter().collect()),
                include_unassigned,
                attribution_available: false,
            },
            paths,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn read_source(
        &self,
        source: &CodexUsageSource,
        repository_key: &str,
        start_ms: u64,
        end_ms: u64,
        bucket_ms: u64,
        bucket_count: usize,
        deadline: Option<Instant>,
        projection: &Projection,
        rate_cards: &[devcoordinator2_api::rate_card::RateCard],
        selected_keys: Option<&[String]>,
        include_unassigned: bool,
    ) -> Result<SourceReport, String> {
        let filtered = selected_keys.is_some() || !include_unassigned;
        let deadline = deadline.unwrap_or_else(|| Instant::now() + QUERY_TIMEOUT);
        let _ = rate_cards;
        if Instant::now() >= deadline {
            return Err("query_budget_exhausted".into());
        }
        if has_usage_v2_manifest(source) {
            let summary = if let Projection::Collection(row) = projection {
                self.api.collection_headline(
                    source,
                    &row.views,
                    repository_key,
                    start_ms,
                    end_ms,
                    deadline,
                )
            } else if matches!(projection, Projection::Headline) {
                self.api.summary_headline(
                    source,
                    Some(repository_key),
                    selected_keys,
                    include_unassigned,
                    start_ms,
                    end_ms,
                    deadline.min(Instant::now() + collector_api::API_BUDGET),
                )
            } else {
                self.api.summary(
                    source,
                    Some(repository_key),
                    selected_keys,
                    include_unassigned,
                    start_ms,
                    end_ms,
                    deadline.min(Instant::now() + collector_api::API_BUDGET),
                )
            }?;
            // Only a valid reply can establish missing attribution. Keep
            // contract, parameter and transport failures distinguishable.
            if filtered {
                summary.require_worktree_attribution()?;
            }
            let layout = TokenBuckets::Series {
                width_ms: bucket_ms,
                count: bucket_count,
            };
            if matches!(projection, Projection::Headline) && !filtered && bucket_count > 1 {
                return Ok(self.api.progress_series(source, &summary, layout, deadline));
            }
            return Ok(summary.source_report(
                Some(repository_key),
                layout,
                selected_keys,
                include_unassigned,
            ));
        }
        Err("legacy_source_unsupported".into())
    }

    fn rate_cards(&self) -> Result<RateCardSnapshot, ProtocolError> {
        self.authority
            .read(|connection| Ok(crate::rate_card::snapshot_rows(connection)?))
            .map_err(database_error)
    }

    fn now_ms(&self) -> Result<u64, ProtocolError> {
        u64::try_from(self.clock.now_utc().unix_timestamp_nanos() / 1_000_000).map_err(|_| {
            ProtocolError::new(
                ErrorCode::InternalError,
                "usage timestamp is before Unix epoch",
            )
        })
    }

    fn timestamp(&self) -> Result<String, ProtocolError> {
        self.clock
            .now_utc()
            .format(TIMESTAMP_FORMAT)
            .map_err(|error| {
                ProtocolError::new(ErrorCode::InternalError, "cannot format usage timestamp")
                    .with_detail(error.to_string())
            })
    }
}

fn source_progress(_: &CodexUsageSource) -> Option<UsageSnapshot> {
    None
}

// A retained measurement can report a pending source read as an event
// while a cold read reports the same reason under unavailable collectors.
fn source_read_pending(coverage: &UsageCoverage) -> bool {
    coverage
        .unavailable_reasons
        .keys()
        .chain(coverage.events.keys())
        .any(|reason| collector_api::is_pending(reason))
}

fn source_publishing(source: &UsageSourceSnapshot) -> bool {
    source.freshness == "refreshing" || source.pending_entries > 0 || source.pending_corrections > 0
}

/// Progress omits source snapshots. Preserve the reason for a refreshing
/// publication without exposing any source identifiers or changing freshness.
pub(crate) fn progress_snapshot(coverage: &UsageCoverage) -> Option<UsageSnapshot> {
    let mut snapshot = coverage.snapshot.clone()?;
    if snapshot.refreshing
        && !snapshot.refresh_failed
        && snapshot.progress_stage.is_none()
        && snapshot.progress_completed.is_none()
        && snapshot.progress_total.is_none()
        && coverage.loading.is_none()
        && !source_read_pending(coverage)
        && coverage.sources.len() == coverage.available_collectors as usize
        && coverage.sources.iter().all(|source| {
            source.source == "usage-v2"
                && source.contract_version == 1
                && source.format_version == 3
                && source.source_watermark.starts_with("usage-v2:")
        })
        && coverage.sources.iter().any(source_publishing)
    {
        snapshot.progress_stage = Some("producer_publication".into());
    }
    Some(snapshot)
}

#[cfg(test)]
fn has_worktree_attribution(connection: &Connection) -> Result<bool, String> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('repository_attributions') WHERE name='worktree_id')",
            [],
            |row| row.get(0),
        )
        .map_err(|_| "source_unavailable".into())
}

/// Retain facts by their effective token-owning operation. A covered tool
/// observation therefore follows its request rather than its reporting tool.
/// The same facts feed totals, components, activity, model cost and the chart.
#[cfg(test)]
fn filter_worktree_facts(
    connection: &Connection,
    family: &[String],
    facts: &mut review_facts::Facts,
    selected: Option<&[String]>,
    include_unassigned: bool,
) -> Result<(), String> {
    let family = serde_json::to_string(family).map_err(|_| "source_unavailable")?;
    let ids = serde_json::to_string(&facts.operations.keys().collect::<Vec<_>>())
        .map_err(|_| "source_unavailable")?;
    let mut query = connection
        .prepare("SELECT operation_id,worktree_id FROM repository_attributions WHERE repository_id IN (SELECT value FROM json_each(?1)) AND operation_id IN (SELECT value FROM json_each(?2))")
        .map_err(|_| "source_unavailable")?;
    let rows = query
        .query_map(rusqlite::params![family, ids], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })
        .map_err(|_| "source_unavailable")?;
    let mut assigned = BTreeSet::new();
    let mut matching = BTreeSet::new();
    for row in rows {
        let (owner, key) = row.map_err(|_| "source_unavailable")?;
        if let Some(key) = key {
            assigned.insert(owner.clone());
            if selected.is_none_or(|selected| selected.contains(&key)) {
                matching.insert(owner);
            }
        }
    }
    facts
        .operations
        .retain(|id, _| matching.contains(id) || include_unassigned && !assigned.contains(id));
    facts
        .tokens
        .retain(|token| facts.operations.contains_key(&token.owner));
    facts
        .waits
        .retain(|owner, _| facts.operations.contains_key(owner));
    Ok(())
}

#[cfg(test)]
fn add_cached_dimension_costs(
    connection: &Connection,
    report: &mut SourceReport,
    family: &[String],
    start_ms: u64,
    end_ms: u64,
    rate_cards: &[devcoordinator2_api::rate_card::RateCard],
) -> Result<(), String> {
    let repositories = serde_json::to_string(family).map_err(|_| "source_unavailable")?;
    let lower_hour = i64_value(start_ms / 3_600_000)?;
    let upper_hour = i64_value(end_ms.saturating_add(3_599_999) / 3_600_000)?;
    let sql = r#"
        SELECT hour_index, model, provider_kind, phase, activity, provenance,
               category_path, measured_tokens, unknown_observations,
               observation_count, coverage_state
          FROM _usage_report_dimension_tokens INDEXED BY sqlite_autoindex__usage_report_dimension_tokens_1
         WHERE hour_index >= ?2 AND hour_index < ?3
           AND repository_bucket IN (SELECT value FROM json_each(?1))
           AND measurement_provenance = 'provider_reported'
           AND category_path IN (
             'input_tokens', 'input_tokens_details.cached_tokens',
             'input_tokens_details.cache_write_tokens', 'output_tokens',
             'output_tokens_details.reasoning_tokens', 'total_tokens'
           )
    "#;
    let mut statement = connection.prepare(sql).map_err(|_| "source_unavailable")?;
    let mut rows = statement
        .query(rusqlite::params![repositories, lower_hour, upper_hour])
        .map_err(|_| "source_unavailable")?;
    let mut groups =
        BTreeMap::<(String, String, String, String, String), CachedCostAggregate>::new();
    while let Some(row) = rows.next().map_err(|_| "source_unavailable")? {
        let hour: u64 = row
            .get::<_, i64>(0)
            .map_err(|_| "source_unavailable")?
            .try_into()
            .map_err(|_| "source_unavailable")?;
        let model = safe_label(&row.get::<_, String>(1).map_err(|_| "source_unavailable")?);
        let provider = safe_label(&row.get::<_, String>(2).map_err(|_| "source_unavailable")?);
        let phase = safe_phase(&row.get::<_, String>(3).map_err(|_| "source_unavailable")?);
        let activity = safe_label(&row.get::<_, String>(4).map_err(|_| "source_unavailable")?);
        let provenance = safe_label(&row.get::<_, String>(5).map_err(|_| "source_unavailable")?);
        let category = row.get::<_, String>(6).map_err(|_| "source_unavailable")?;
        let value: u64 = row
            .get::<_, i64>(7)
            .map_err(|_| "source_unavailable")?
            .try_into()
            .map_err(|_| "source_unavailable")?;
        let unknown: u64 = row
            .get::<_, i64>(8)
            .map_err(|_| "source_unavailable")?
            .try_into()
            .map_err(|_| "source_unavailable")?;
        let observations: u64 = row
            .get::<_, i64>(9)
            .map_err(|_| "source_unavailable")?
            .try_into()
            .map_err(|_| "source_unavailable")?;
        let coverage = safe_coverage(&row.get::<_, String>(10).map_err(|_| "source_unavailable")?);
        let key = (phase, activity, provenance, model, provider);
        let group = groups.entry(key).or_default();
        *group.values.entry(category).or_default() = group
            .values
            .get(&category)
            .copied()
            .unwrap_or(0)
            .saturating_add(value);
        group.observations = group.observations.max(observations);
        group.unknown_observations = group
            .unknown_observations
            .saturating_add(unknown)
            .saturating_add(u64::from(coverage != CoverageState::Complete));
        group.latest_at_ms = group.latest_at_ms.max(hour.saturating_mul(3_600_000));
    }
    for ((phase, activity, _provenance, model, provider), group) in groups {
        let Some(observations) = (group.observations > 0).then_some(group.observations) else {
            continue;
        };
        report.evidence = true;
        for (category, value) in &group.values {
            if category == "total_tokens" && report.tokens.contains_key(category) {
                continue;
            }
            *report.tokens.entry(category.clone()).or_default() = report
                .tokens
                .get(category)
                .copied()
                .unwrap_or(0)
                .saturating_add(i128::from(*value));
        }
        let bucket = aggregate_cost(
            &provider,
            &model,
            &group.values,
            observations,
            group.unknown_observations > 0,
            group.latest_at_ms,
            rate_cards,
        );
        merge_cost_bucket(
            report
                .activity_costs
                .entry((phase.clone(), activity.clone()))
                .or_default(),
            &bucket,
        );
        report.model_request_count = report.model_request_count.saturating_add(observations);
        report.operation_count = report.operation_count.saturating_add(observations);
        *report
            .activity_operations
            .entry((phase, activity))
            .or_default() += observations;
    }
    Ok(())
}

#[cfg(test)]
fn add_coverage(
    connection: &Connection,
    report: &mut SourceReport,
    operations: &HashMap<String, Operation>,
    start_ms: u64,
    end_ms: u64,
    bucket_ms: u64,
    bucket_count: usize,
) -> Result<(), String> {
    let mut operation_ids = operations.keys().cloned().collect::<Vec<_>>();
    operation_ids.sort();
    for identifiers in operation_ids.chunks(SQLITE_VARIABLE_CHUNK) {
        let mut values = identifiers
            .iter()
            .cloned()
            .map(SqlValue::Text)
            .collect::<Vec<_>>();
        values.push(SqlValue::Integer(i64_value(start_ms)?));
        values.push(SqlValue::Integer(i64_value(end_ms)?));
        let sql = format!(
            "SELECT operation_id,coverage_state,occurred_at_ms FROM coverage_events WHERE operation_id IN ({}) AND occurred_at_ms>=? AND occurred_at_ms<?",
            placeholders(identifiers.len())
        );
        let mut statement = connection
            .prepare(&sql)
            .map_err(|_| "source_unavailable".to_owned())?;
        let mut rows = statement
            .query(params_from_iter(values))
            .map_err(|_| "source_unavailable".to_owned())?;
        while let Some(row) = rows.next().map_err(|_| "source_unavailable".to_owned())? {
            let coverage = safe_coverage(
                &row.get::<_, String>(1)
                    .map_err(|_| "source_unavailable".to_owned())?,
            );
            let at = u64::try_from(
                row.get::<_, i64>(2)
                    .map_err(|_| "source_unavailable".to_owned())?,
            )
            .map_err(|_| "source_unavailable".to_owned())?;
            increment(&mut report.coverage_events, coverage_name(&coverage));
            report.evidence = true;
            if coverage != CoverageState::Complete
                && let Some(index) = bucket_index(at, start_ms, bucket_ms, bucket_count)
            {
                report.bucket_coverage[index] = CoverageState::Partial;
            }
        }
    }
    Ok(())
}

fn merge_loading(loading: &mut Option<UsageLoading>, candidate: Option<UsageLoading>) {
    let Some(candidate) = candidate else { return };
    if let Some(existing) = loading {
        if existing.state != candidate.state {
            existing.state = "reading".into();
        }
        existing.elapsed_ms = existing.elapsed_ms.max(candidate.elapsed_ms);
    } else {
        *loading = Some(candidate);
    }
}

#[allow(clippy::too_many_arguments)]
fn combine(
    repository: &RepositoryRecord,
    range: UsageRange,
    now_ms: u64,
    start_ms: u64,
    bucket_ms: u64,
    bucket_count: usize,
    reports: &[(u32, SourceReport)],
    failures: BTreeMap<String, u64>,
    mut loading: Option<UsageLoading>,
    configured: usize,
) -> UsageRepository {
    let mut tokens = BTreeMap::new();
    let mut unavailable_tokens = BTreeSet::new();
    let mut token_coverage = BTreeMap::new();
    let mut coverage_events = BTreeMap::new();
    let mut series = vec![BTreeMap::new(); bucket_count];
    let mut token_buckets_observed = vec![false; bucket_count];
    let mut bucket_coverage = vec![CoverageState::Unobserved; bucket_count];
    let mut activities = BTreeMap::new();
    let mut activity_operations = BTreeMap::new();
    let mut activity_provenance = BTreeMap::new();
    let mut outcomes = BTreeMap::new();
    let mut families = BTreeMap::new();
    let mut request_intervals = Vec::new();
    let mut execution_intervals = Vec::new();
    let mut agent_intervals: BTreeMap<String, Vec<(u64, u64)>> = BTreeMap::new();
    let mut phase_intervals: BTreeMap<String, Vec<(u64, u64)>> = BTreeMap::new();
    let mut phase_unknown = BTreeMap::new();
    let mut supplied_phase_ms = BTreeMap::<String, u64>::new();
    let mut supplied_request_ms: Option<u64> = None;
    let mut activity_costs = BTreeMap::<(String, String), CostBuckets>::new();
    let mut outcome_costs = BTreeMap::<String, CostBuckets>::new();
    let mut request_unknown = 0_u64;
    let mut execution_unknown = 0_u64;
    let mut supplied_execution_wall: Option<MeasuredTime> = None;
    let mut supplied_agent_ms = 0_u64;
    let mut agent_unknown = 0_u64;
    let mut operation_count = 0_u64;
    let mut model_requests = 0_u64;
    let mut tool_calls = 0_u64;
    let mut freshest = None;
    let mut contributed = 0_usize;
    let mut report_has_gaps = false;
    // Count pending reads even when an identity or timing lookup is missing.
    let mut pending_sources = failures
        .iter()
        .filter(|(reason, _)| collector_api::is_pending(reason))
        .map(|(_, count)| *count)
        .sum::<u64>();
    let mut schemas = BTreeSet::new();
    let mut taxonomies = BTreeSet::new();
    for (uid, report) in reports {
        // A saved report can be refreshing even though it supplied data.
        if !report.pending_detail
            && report
                .coverage_events
                .keys()
                .any(|reason| collector_api::is_pending(reason))
        {
            pending_sources += 1;
            merge_loading(&mut loading, report.loading.clone());
        }
        schemas.insert(report.database_schema);
        taxonomies.insert(report.taxonomy_version);
        for category in &report.unavailable_tokens {
            unavailable_tokens.insert(category.clone());
            tokens.remove(category);
        }
        for (category, value) in &report.tokens {
            add_token_quantity(&mut tokens, &mut unavailable_tokens, category, *value);
        }
        merge_counts(&mut token_coverage, &report.token_observations);
        merge_counts(&mut coverage_events, &report.coverage_events);
        for (index, values) in report.phase_series.iter().enumerate() {
            merge_counts(&mut series[index], values);
            let observed = report
                .token_buckets_observed
                .get(index)
                .copied()
                .unwrap_or(!values.is_empty());
            if observed {
                token_buckets_observed[index] = true;
            }
            match report.bucket_coverage[index] {
                CoverageState::Partial => bucket_coverage[index] = CoverageState::Partial,
                CoverageState::Complete if bucket_coverage[index] == CoverageState::Unobserved => {
                    bucket_coverage[index] = CoverageState::Complete;
                }
                _ => {}
            }
        }
        merge_pair_counts(&mut activities, &report.activities);
        merge_pair_counts(&mut activity_operations, &report.activity_operations);
        merge_triple_counts(&mut activity_provenance, &report.activity_provenance);
        for (key, value) in &report.activity_costs {
            merge_cost_bucket(activity_costs.entry(key.clone()).or_default(), value);
        }
        for (key, value) in &report.outcome_costs {
            merge_cost_bucket(outcome_costs.entry(key.clone()).or_default(), value);
        }
        merge_counts(&mut outcomes, &report.tool_outcomes);
        merge_counts(&mut families, &report.tool_families);
        request_intervals.extend_from_slice(&report.request_intervals);
        execution_intervals.extend_from_slice(&report.execution_intervals);
        for (agent, intervals) in &report.agent_intervals {
            agent_intervals
                .entry(format!("{uid}:{agent}"))
                .or_default()
                .extend_from_slice(intervals);
        }
        for (phase, intervals) in &report.phase_intervals {
            phase_intervals
                .entry(phase.clone())
                .or_default()
                .extend_from_slice(intervals);
        }
        request_unknown = request_unknown.saturating_add(report.request_unknown);
        // Distinct collectors' scalar spans may overlap. Only the longest
        // observed span is a lower bound when both are positive.
        if let Some(ms) = report.supplied_request_ms {
            let current = supplied_request_ms.get_or_insert(0);
            if *current > 0 && ms > 0 {
                request_unknown = request_unknown.max(1);
                increment(&mut coverage_events, "request_to_delivery_overlap_unknown");
            }
            *current = (*current).max(ms);
        }
        execution_unknown = execution_unknown.saturating_add(report.execution_unknown);
        agent_unknown = agent_unknown.saturating_add(report.agent_unknown);
        if let Some(wall) = &report.supplied_execution_wall {
            execution_unknown = execution_unknown.saturating_add(wall.unknown_intervals);
            if let Some(previous) = &mut supplied_execution_wall {
                if previous.measured_ms > 0 && wall.measured_ms > 0 {
                    execution_unknown = execution_unknown.max(1);
                    increment(&mut coverage_events, "execution_wall_overlap_unknown");
                }
                previous.measured_ms = previous.measured_ms.max(wall.measured_ms);
            } else {
                supplied_execution_wall = Some(wall.clone());
            }
        }
        if let Some(active) = &report.supplied_agent_active {
            supplied_agent_ms = supplied_agent_ms.saturating_add(active.measured_ms);
            agent_unknown = agent_unknown.saturating_add(active.unknown_intervals);
        }
        merge_counts(&mut phase_unknown, &report.phase_unknown);
        for (phase, ms) in &report.supplied_phase_ms {
            let current = supplied_phase_ms.entry(phase.clone()).or_default();
            if *current > 0 && *ms > 0 {
                let unknown = phase_unknown.entry(phase.clone()).or_default();
                *unknown = (*unknown).max(1);
            }
            *current = (*current).max(*ms);
        }
        operation_count = operation_count.saturating_add(report.operation_count);
        model_requests = model_requests.saturating_add(report.model_request_count);
        tool_calls = tool_calls.saturating_add(report.tool_count);
        freshest = Some(
            freshest
                .unwrap_or(0)
                .max(report.freshest_at_ms.unwrap_or(0)),
        );
        contributed += usize::from(report.evidence);
        report_has_gaps |= report.evidence
            && (report.token_observations.is_empty()
                || (!report.counts_deferred
                    && (report.execution_unknown > 0
                        || report.request_unknown > 0
                        || report.agent_unknown > 0)));
    }
    let invalid_categories = tokens
        .iter()
        .filter(|(category, value)| {
            if collector_api::signed_component(category) {
                i64::try_from(**value).is_err()
            } else {
                u64::try_from(**value).is_err()
            }
        })
        .map(|(category, _)| category.clone())
        .collect::<Vec<_>>();
    for category in invalid_categories {
        tokens.remove(&category);
        unavailable_tokens.insert(category);
    }
    if !unavailable_tokens.is_empty() {
        increment(&mut coverage_events, "token_quantity_overflow");
    }
    let interval_execution_ms = union_ms(&execution_intervals);
    let supplied_execution_ms = supplied_execution_wall
        .as_ref()
        .map_or(0, |wall| wall.measured_ms);
    if interval_execution_ms > 0 && supplied_execution_ms > 0 {
        execution_unknown = execution_unknown.max(1);
        increment(&mut coverage_events, "execution_wall_overlap_unknown");
    }
    let has_gaps = !failures.is_empty()
        || token_coverage.keys().any(|state| state != "complete")
        || coverage_events.keys().any(|state| state != "complete")
        || report_has_gaps;
    let coverage_state = if reports.is_empty() {
        CoverageState::Unavailable
    } else if contributed == 0 {
        CoverageState::Unobserved
    } else if reports.len() == configured && !has_gaps {
        CoverageState::Complete
    } else {
        CoverageState::Partial
    };
    if coverage_state != CoverageState::Complete {
        for coverage in &mut bucket_coverage {
            if *coverage != CoverageState::Unobserved || !failures.is_empty() {
                *coverage = CoverageState::Partial;
            }
        }
    }
    let total_tokens = (!token_coverage.is_empty())
        .then(|| {
            tokens
                .get("total_tokens")
                .and_then(|v| u64::try_from(*v).ok())
        })
        .flatten();
    let mut total_cost_buckets = CostBuckets::default();
    for bucket in activity_costs.values() {
        merge_cost_bucket(&mut total_cost_buckets, bucket);
    }
    total_cost_buckets.source_gaps += failures.values().sum::<u64>();
    let counts_known =
        !reports.is_empty() && reports.iter().all(|(_, report)| !report.counts_deferred);
    let source_cost_supplied = reports
        .iter()
        .any(|(_, report)| report.supplied_cost.is_some());
    let mut total_cost = if reports
        .iter()
        .any(|(_, report)| report.supplied_cost.is_some())
    {
        let estimates = reports
            .iter()
            .map(|(_, report)| {
                report.supplied_cost.clone().unwrap_or_else(|| {
                    let mut buckets = CostBuckets::default();
                    for value in report.activity_costs.values() {
                        merge_cost_bucket(&mut buckets, value);
                    }
                    cost_from_buckets(&buckets)
                })
            })
            .collect::<Vec<_>>();
        collector_api::merge_costs(&estimates, !failures.is_empty())
    } else {
        cost_from_buckets(&total_cost_buckets)
    };
    if counts_known
        && reports
            .iter()
            .all(|(_, report)| report.source_snapshot.is_some())
    {
        total_cost.model_requests = Some(model_requests);
    } else if reports.is_empty() {
        total_cost.model_requests = None;
    }
    if !source_cost_supplied && total_cost_buckets.models.is_empty() {
        total_cost.priced_requests = None;
        total_cost.unknown_requests = None;
        total_cost.priced_observations = None;
        total_cost.unknown_observations = None;
    }
    if reports.iter().any(|(_, report)| report.counts_deferred) {
        total_cost.model_requests = None;
        total_cost.priced_requests = None;
        total_cost.unknown_requests = None;
        // Pricing is deferred, but these are canonical provider component
        // measurements. Retain them for the headline's existing breakdown
        // without valuing them or inventing request/operation counts.
        total_cost.input_tokens = tokens
            .get("input_tokens")
            .and_then(|v| i64::try_from(*v).ok());
        total_cost.cached_input_tokens = tokens
            .get("input_tokens_details.cached_tokens")
            .and_then(|v| i64::try_from(*v).ok());
        total_cost.cache_write_tokens = tokens
            .get("input_tokens_details.cache_write_tokens")
            .and_then(|v| u64::try_from(*v).ok());
        total_cost.output_tokens = tokens
            .get("output_tokens")
            .and_then(|v| i64::try_from(*v).ok());
        total_cost.reasoning_tokens = tokens
            .get("output_tokens_details.reasoning_tokens")
            .and_then(|v| i64::try_from(*v).ok());
        total_cost.uncached_input_tokens = total_cost.uncached_input();
    }
    let mut model_rows = total_cost_buckets
        .models
        .iter()
        .map(|(model, parts)| {
            let cost = cost_from_buckets(&CostBuckets {
                models: BTreeMap::from([(model.clone(), parts.clone())]),
                tokens: parts.tokens,
                operations: parts.requests,
                ..Default::default()
            });
            UsageModelCost {
                model: model
                    .split_once('/')
                    .map_or(model.as_str(), |(_, name)| name)
                    .to_owned(),
                total_tokens: parts.tokens,
                share: total_tokens
                    .filter(|total| *total > 0)
                    .map(|total| parts.tokens as f64 / total as f64),
                model_requests: parts.requests,
                average_usd_micros: cost
                    .estimated_usd_micros
                    .and_then(|value| value.checked_div(parts.requests)),
                cost,
            }
        })
        .collect::<Vec<_>>();
    model_rows.sort_by(|left, right| {
        right
            .cost
            .estimated_usd_micros
            .cmp(&left.cost.estimated_usd_micros)
            .then_with(|| left.model.cmp(&right.model))
    });
    let mut activity_rows = activities
        .keys()
        .chain(activity_operations.keys())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|(phase, activity)| {
            let key = (phase.clone(), activity.clone());
            let value = activities.get(&key).copied().unwrap_or(0);
            // Only sources that measured this category contribute. A missing
            // component on one of them must not turn a subtotal into a price
            // or request count for the whole category.
            let mut prices = Vec::new();
            let mut missing_price = !failures.is_empty();
            let mut missing_operations = false;
            let mut timing = None;
            let mut missing_timing = !failures.is_empty();
            let mut retry_operations = Some(0_u64);
            let mut rework_operations = Some(0_u64);
            for (_, report) in reports {
                if report.activities.contains_key(&key) {
                    if let Some(price) = report.supplied_activity_costs.get(&key) {
                        prices.push(price.clone());
                    } else {
                        missing_price = true;
                    }
                    missing_operations |= !report.activity_operations.contains_key(&key);
                    if let Some(value) = report.activity_timing.get(&key) {
                        if let Some(total) = &mut timing {
                            merge_activity_timing(total, value);
                        } else {
                            timing = Some(value.clone());
                        }
                    } else {
                        missing_timing = true;
                    }
                    retry_operations = retry_operations.and_then(|total| {
                        total.checked_add((*report.activity_retries.get(&key)?)?)
                    });
                    rework_operations = rework_operations
                        .and_then(|total| total.checked_add((*report.activity_rework.get(&key)?)?));
                }
            }
            if missing_timing && let Some(measured) = &mut timing {
                measured.active_agent_ms.exact = None;
                measured.elapsed_execution_ms.exact = None;
                measured.recorded_wait_ms.exact = None;
                increment(&mut measured.unknown_reasons, "source_timing_unavailable");
            }
            let price = match prices.as_slice() {
                [] => activity_costs.get(&key).map(cost_from_buckets),
                [price] if !missing_price => Some(price.clone()),
                _ => Some(collector_api::merge_costs(&prices, missing_price)),
            };
            UsageActivity {
                phase: phase.clone(),
                activity: activity.clone(),
                total_tokens: value,
                share: total_tokens
                    .filter(|total| *total > 0)
                    .map(|total| value as f64 / total as f64),
                operations: activity_operations
                    .get(&key)
                    .copied()
                    .filter(|_| !missing_operations),
                retry_operations: retry_operations
                    .filter(|_| !missing_operations && failures.is_empty()),
                rework_operations: rework_operations
                    .filter(|_| !missing_operations && failures.is_empty()),
                timing,
                provenance: activity_provenance
                    .iter()
                    .filter(|((p, a, _), _)| p == &phase && a == &activity)
                    .map(|((_, _, provenance), count)| (provenance.clone(), *count))
                    .collect(),
                cost: price.unwrap_or_else(|| UsageCost {
                    status: "unavailable".into(),
                    basis: "api_equivalent".into(),
                    currency: "USD".into(),
                    processing_tier: "standard".into(),
                    ..Default::default()
                }),
            }
        })
        .collect::<Vec<_>>();
    activity_rows.sort_by(|left, right| {
        right
            .total_tokens
            .cmp(&left.total_tokens)
            .then_with(|| left.phase.cmp(&right.phase))
            .then_with(|| left.activity.cmp(&right.activity))
    });
    let mut outcome_rows = outcome_costs
        .iter()
        .map(|(outcome_id, bucket)| {
            let tokens = bucket.tokens;
            UsageOutcome {
                outcome_id: outcome_id.clone(),
                title: None,
                phase: None,
                activity: None,
                total_tokens: tokens,
                share: total_tokens
                    .filter(|total| *total > 0)
                    .map(|total| tokens as f64 / total as f64),
                operations: bucket.operations,
                cost: cost_from_buckets(bucket),
            }
        })
        .collect::<Vec<_>>();
    outcome_rows.sort_by(|left, right| {
        right
            .cost
            .estimated_usd_micros
            .cmp(&left.cost.estimated_usd_micros)
    });
    let interval_request_ms = request_intervals
        .iter()
        .map(|(_, end)| *end)
        .max()
        .zip(request_intervals.iter().map(|(start, _)| *start).min())
        .map_or(0, |(end, start)| end.saturating_sub(start));
    let request_ms = interval_request_ms.max(supplied_request_ms.unwrap_or_default());
    if (contributed > 0 && request_intervals.is_empty() && supplied_request_ms.is_none())
        || (interval_request_ms > 0 && supplied_request_ms.is_some_and(|ms| ms > 0))
    {
        request_unknown = request_unknown.max(1);
    }
    let execution_ms = interval_execution_ms.max(supplied_execution_ms);
    let agent_ms = agent_intervals
        .values()
        .map(|intervals| union_ms(intervals))
        .fold(supplied_agent_ms, u64::saturating_add);
    let phases = phase_intervals
        .keys()
        .chain(phase_unknown.keys())
        .chain(supplied_phase_ms.keys())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|phase| {
            let intervals = union_ms(
                phase_intervals
                    .get(&phase)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
            );
            let supplied = supplied_phase_ms.get(&phase).copied().unwrap_or(0);
            PhaseTime {
                measured_ms: intervals.max(supplied),
                unknown_intervals: phase_unknown
                    .get(&phase)
                    .copied()
                    .unwrap_or(0)
                    .max(u64::from(intervals > 0 && supplied > 0)),
                phase,
            }
        })
        .collect();
    let points = series
        .into_iter()
        .enumerate()
        .map(|(index, values)| {
            let phases = PHASES
                .iter()
                .map(|phase| ((*phase).into(), values.get(*phase).copied().unwrap_or(0)))
                .collect::<BTreeMap<_, _>>();
            UsageSeriesPoint {
                bucket_start_ms: start_ms.saturating_add(bucket_ms.saturating_mul(index as u64)),
                bucket_end_ms: start_ms.saturating_add(bucket_ms.saturating_mul(index as u64 + 1)),
                coverage: bucket_coverage[index].clone(),
                total_tokens: (token_buckets_observed[index]
                    && !unavailable_tokens.contains("total_tokens"))
                .then(|| phases.values().copied().try_fold(0u64, u64::checked_add))
                .flatten(),
                phases,
            }
        })
        .collect();
    let mut family_rows = families
        .into_iter()
        .map(|(family, count)| ToolFamily { family, count })
        .collect::<Vec<_>>();
    family_rows.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| left.family.cmp(&right.family))
    });
    let snapshots = reports
        .iter()
        .filter_map(|(_, report)| report.snapshot.as_ref())
        .collect::<Vec<_>>();
    let pending = pending_sources != 0;
    if pending_sources > 1
        && let Some(progress) = &mut loading
    {
        // One source's timing profile cannot predict completion for the set.
        progress.estimated_remaining_ms = None;
        progress.estimate_samples = 0;
        progress.estimate_basis = None;
        if progress.state == "estimate_exceeded" {
            progress.state = "reading".into();
        }
    }
    let snapshot =
        (!snapshots.is_empty() || pending).then(|| devcoordinator2_api::results::UsageSnapshot {
            updated_at_ms: snapshots.iter().filter_map(|s| s.updated_at_ms).min(),
            refreshing: pending || snapshots.iter().any(|s| s.refreshing),
            refresh_failed: snapshots.iter().any(|s| s.refresh_failed),
            progress_completed: snapshots.iter().filter_map(|s| s.progress_completed).min(),
            progress_total: snapshots.iter().filter_map(|s| s.progress_total).max(),
            progress_stage: if pending {
                Some("source_read".into())
            } else {
                snapshots.iter().find_map(|s| s.progress_stage.clone())
            },
        });
    UsageRepository {
        repository_id: repository.repository_id.clone(),
        display_name: repository.display_name.clone(),
        range,
        generated_at_ms: now_ms,
        coverage: UsageCoverage {
            sources: reports
                .iter()
                .filter_map(|(_, report)| report.source_snapshot.clone())
                .collect(),
            snapshot,
            loading,
            state: coverage_state.clone(),
            has_gaps: coverage_state != CoverageState::Complete,
            configured_collectors: u32::try_from(configured).unwrap_or(u32::MAX),
            available_collectors: u32::try_from(reports.len()).unwrap_or(u32::MAX),
            contributing_collectors: u32::try_from(contributed).unwrap_or(u32::MAX),
            freshest_at_ms: freshest.filter(|value| *value > 0),
            events: coverage_events,
            token_observations: token_coverage,
            unavailable_reasons: failures,
            database_schemas: schemas.into_iter().collect(),
            taxonomy_versions: taxonomies.into_iter().collect(),
        },
        totals: UsageTotals {
            total_tokens,
            input_tokens: tokens
                .get("input_tokens")
                .and_then(|v| i64::try_from(*v).ok()),
            cached_input_tokens: tokens
                .get("input_tokens_details.cached_tokens")
                .and_then(|v| i64::try_from(*v).ok()),
            output_tokens: tokens
                .get("output_tokens")
                .and_then(|v| i64::try_from(*v).ok()),
            reasoning_tokens: tokens
                .get("output_tokens_details.reasoning_tokens")
                .and_then(|v| i64::try_from(*v).ok()),
            model_requests: counts_known.then_some(model_requests),
            tool_calls: counts_known.then_some(tool_calls),
            operations: counts_known.then_some(operation_count),
            cost: total_cost,
        },
        series: points,
        activities: activity_rows,
        models: model_rows,
        outcomes: outcome_rows,
        time: UsageTime {
            request_to_delivery: MeasuredTime {
                measured_ms: request_ms,
                unknown_intervals: request_unknown,
            },
            execution_wall: MeasuredTime {
                measured_ms: execution_ms,
                unknown_intervals: execution_unknown,
            },
            summed_agent_active: MeasuredTime {
                measured_ms: agent_ms,
                unknown_intervals: agent_unknown,
            },
            phases,
        },
        tools: UsageTools {
            outcomes: outcomes
                .into_iter()
                .map(|(outcome, count)| ToolOutcome { outcome, count })
                .collect(),
            families: family_rows,
        },
        semantics: UsageSemantics {
            tokens: "provider total_tokens only; cached input and reasoning are subsets".into(),
            time: "wall, execution, phase, agent, and tool durations are separate".into(),
            coverage: "partial and unavailable collectors never contribute synthetic zeroes".into(),
        },
        worktree_scope: None,
    }
}

pub(crate) struct UserRecord {
    pub(crate) name: OsString,
    pub(crate) home: OsString,
    pub(crate) gid: u32,
}

pub(crate) fn user_record(uid: u32) -> io::Result<UserRecord> {
    let mut buffer = vec![0_u8; 16 * 1024];
    // SAFETY: A zeroed passwd value is a valid getpwuid_r output buffer.
    let mut record: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result = std::ptr::null_mut();
    // SAFETY: Every pointer names live writable storage for the stated length.
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            &mut record,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    if result.is_null() || record.pw_name.is_null() || record.pw_dir.is_null() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "user not found"));
    }
    // SAFETY: Successful getpwuid_r returned NUL-terminated values backed by
    // `buffer`, which remains live through these copies.
    let name = OsString::from_vec(
        unsafe { CStr::from_ptr(record.pw_name) }
            .to_bytes()
            .to_vec(),
    );
    // SAFETY: Same getpwuid_r contract as pw_name.
    let home = OsString::from_vec(unsafe { CStr::from_ptr(record.pw_dir) }.to_bytes().to_vec());
    Ok(UserRecord {
        name,
        home,
        gid: record.pw_gid,
    })
}

pub(crate) struct ProbeOutput {
    pub(crate) status: std::process::ExitStatus,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stdout_truncated: bool,
}

pub(crate) fn run_probe_with_limit(
    mut command: Command,
    deadline: Instant,
    output_limit: usize,
) -> Result<ProbeOutput, String> {
    if Instant::now() >= deadline {
        return Err("query_budget_exhausted".into());
    }
    command.process_group(0);
    let mut child = command.spawn().map_err(|_| "source_unavailable")?;
    let Some(stdout) = child.stdout.take() else {
        kill_probe_group(&mut child);
        return Err("source_unavailable".into());
    };
    let Some(stderr) = child.stderr.take() else {
        kill_probe_group(&mut child);
        return Err("source_unavailable".into());
    };
    let output_overflow = Arc::new(AtomicBool::new(false));
    let stdout_complete = Arc::new(AtomicBool::new(false));
    let stderr_complete = Arc::new(AtomicBool::new(false));
    let stdout = {
        let output_overflow = output_overflow.clone();
        let complete = stdout_complete.clone();
        thread::spawn(move || read_capture(stdout, output_limit, output_overflow, complete))
    };
    let stderr = {
        let output_overflow = output_overflow.clone();
        let complete = stderr_complete.clone();
        thread::spawn(move || read_capture(stderr, output_limit, output_overflow, complete))
    };
    let status = loop {
        if output_overflow.load(Ordering::Acquire) {
            kill_probe_group(&mut child);
            let _ = stdout.join();
            let _ = stderr.join();
            return Err("source_unavailable".into());
        }
        let child_status = match child.try_wait() {
            Ok(status) => status,
            Err(_) => {
                kill_probe_group(&mut child);
                let _ = stdout.join();
                let _ = stderr.join();
                return Err("source_unavailable".into());
            }
        };
        if let Some(status) = child_status
            && stdout_complete.load(Ordering::Acquire)
            && stderr_complete.load(Ordering::Acquire)
        {
            break status;
        }
        let now = Instant::now();
        if now >= deadline {
            kill_probe_group(&mut child);
            let _ = stdout.join();
            let _ = stderr.join();
            return Err("query_budget_exhausted".into());
        }
        thread::sleep(PROCESS_POLL.min(deadline.saturating_duration_since(now)));
    };
    let (stdout, stdout_truncated) = stdout
        .join()
        .map_err(|_| "source_unavailable")?
        .map_err(|_| "source_unavailable")?;
    let (_stderr, _stderr_truncated) = stderr
        .join()
        .map_err(|_| "source_unavailable")?
        .map_err(|_| "source_unavailable")?;
    Ok(ProbeOutput {
        status,
        stdout,
        stdout_truncated,
    })
}

fn kill_probe_group(child: &mut std::process::Child) {
    let pid = rustix::process::Pid::from_raw(child.id() as i32);
    if let Some(pid) = pid {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::TERM);
        thread::sleep(PROCESS_POLL);
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    } else {
        let _ = child.kill();
    }
    let _ = child.wait();
}

fn read_capture(
    mut source: impl Read,
    limit: usize,
    output_overflow: Arc<AtomicBool>,
    complete: Arc<AtomicBool>,
) -> io::Result<(Vec<u8>, bool)> {
    let mut output = Vec::new();
    let mut buffer = [0_u8; 8 * 1024];
    let mut truncated = false;
    loop {
        let read = source.read(&mut buffer)?;
        if read == 0 {
            complete.store(true, Ordering::Release);
            return Ok((output, truncated));
        }
        let remaining = limit.saturating_sub(output.len());
        output.extend_from_slice(&buffer[..read.min(remaining)]);
        if read > remaining {
            truncated = true;
            output_overflow.store(true, Ordering::Release);
            complete.store(true, Ordering::Release);
            return Ok((output, truncated));
        }
    }
}

fn usage_window(range: &UsageRange, now_ms: u64) -> (u64, u64, u64, usize) {
    let (bucket, count) = match range {
        UsageRange::Hours24 => (60 * 60 * 1_000, 24),
        UsageRange::Days7 => (6 * 60 * 60 * 1_000, 28),
        UsageRange::Days30 => (24 * 60 * 60 * 1_000, 30),
    };
    let aligned_end = now_ms.div_ceil(bucket).saturating_mul(bucket);
    (
        aligned_end.saturating_sub(bucket.saturating_mul(count as u64)),
        now_ms,
        bucket,
        count,
    )
}

fn range_name(range: &UsageRange) -> &'static str {
    match range {
        UsageRange::Hours24 => "24h",
        UsageRange::Days7 => "7d",
        UsageRange::Days30 => "30d",
    }
}

fn bucket_index(at: u64, start: u64, bucket: u64, count: usize) -> Option<usize> {
    let index = at.checked_sub(start)?.checked_div(bucket)?;
    usize::try_from(index).ok().filter(|index| *index < count)
}

fn union_ms(intervals: &[(u64, u64)]) -> u64 {
    let mut intervals = intervals.to_vec();
    intervals.sort_unstable();
    let Some((mut start, mut end)) = intervals.first().copied() else {
        return 0;
    };
    let mut total = 0_u64;
    for (next_start, next_end) in intervals.into_iter().skip(1) {
        if next_start <= end {
            end = end.max(next_end);
        } else {
            total = total.saturating_add(end.saturating_sub(start));
            start = next_start;
            end = next_end;
        }
    }
    total.saturating_add(end.saturating_sub(start))
}

#[cfg(test)]
fn subtract(base: (u64, u64), exclusions: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut relevant = exclusions
        .iter()
        .map(|(start, end)| (base.0.max(*start), base.1.min(*end)))
        .filter(|(start, end)| start <= end)
        .collect::<Vec<_>>();
    relevant.sort_unstable();
    let mut result = Vec::new();
    let mut cursor = base.0;
    for (start, end) in relevant {
        if start > cursor {
            result.push((cursor, start));
        }
        cursor = cursor.max(end);
    }
    if cursor < base.1 {
        result.push((cursor, base.1));
    }
    result
}

#[cfg(test)]
fn placeholders(count: usize) -> String {
    std::iter::repeat_n("?", count)
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
fn i64_value(value: u64) -> Result<i64, String> {
    i64::try_from(value).map_err(|_| "source_unavailable".into())
}

fn valid_repository_key(value: &str) -> bool {
    value.strip_prefix("repo_").is_some_and(|digest| {
        digest.len() == 40 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn safe_phase(value: &str) -> String {
    if PHASES.contains(&value) {
        value.into()
    } else {
        "unattributed".into()
    }
}

fn safe_label(value: &str) -> String {
    if !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        value.into()
    } else {
        "unknown".into()
    }
}

#[cfg(test)]
fn safe_coverage(value: &str) -> CoverageState {
    match value {
        "complete" => CoverageState::Complete,
        "unavailable" => CoverageState::Unavailable,
        "unobserved" => CoverageState::Unobserved,
        _ => CoverageState::Partial,
    }
}

#[cfg(test)]
fn coverage_name(value: &CoverageState) -> &'static str {
    match value {
        CoverageState::Complete => "complete",
        CoverageState::Partial => "partial",
        CoverageState::Unavailable => "unavailable",
        CoverageState::Unobserved => "unobserved",
    }
}

#[cfg(test)]
fn tool_outcome(value: Option<&str>) -> &'static str {
    match value {
        Some("completed") => "completed",
        Some("failed") => "failed",
        Some("denied") => "rejected",
        Some("cancelled" | "superseded" | "interrupted") => "interrupted",
        _ => "unknown",
    }
}

fn increment(values: &mut BTreeMap<String, u64>, name: &str) {
    let value = values.entry(name.into()).or_default();
    *value = value.saturating_add(1);
}

#[cfg(test)]
fn increment_pair(values: &mut BTreeMap<(String, String), u64>, key: (&str, &str), amount: u64) {
    let value = values.entry((key.0.into(), key.1.into())).or_default();
    *value = value.saturating_add(amount);
}

#[cfg(test)]
fn increment_triple(
    values: &mut BTreeMap<(String, String, String), u64>,
    key: (&str, &str, &str),
    amount: u64,
) {
    let value = values
        .entry((key.0.into(), key.1.into(), key.2.into()))
        .or_default();
    *value = value.saturating_add(amount);
}

fn add_token_quantity(
    target: &mut BTreeMap<String, i128>,
    unavailable: &mut BTreeSet<String>,
    category: &str,
    amount: i128,
) {
    if unavailable.contains(category) {
        return;
    }
    if let Some(value) = target
        .get(category)
        .copied()
        .unwrap_or_default()
        .checked_add(amount)
    {
        target.insert(category.to_owned(), value);
    } else {
        target.remove(category);
        unavailable.insert(category.to_owned());
    }
}

fn merge_counts(target: &mut BTreeMap<String, u64>, source: &BTreeMap<String, u64>) {
    for (key, amount) in source {
        let value = target.entry(key.clone()).or_default();
        *value = value.saturating_add(*amount);
    }
}

fn merge_pair_counts(
    target: &mut BTreeMap<(String, String), u64>,
    source: &BTreeMap<(String, String), u64>,
) {
    for (key, amount) in source {
        let value = target.entry(key.clone()).or_default();
        *value = value.saturating_add(*amount);
    }
}

fn merge_triple_counts(
    target: &mut BTreeMap<(String, String, String), u64>,
    source: &BTreeMap<(String, String, String), u64>,
) {
    for (key, amount) in source {
        let value = target.entry(key.clone()).or_default();
        *value = value.saturating_add(*amount);
    }
}

fn source_error(reason: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::InternalError, reason.into())
}

fn database_error(error: DatabaseError) -> ProtocolError {
    match error {
        DatabaseError::Domain(error) => error,
        other => ProtocolError::new(ErrorCode::InternalError, "usage link storage failed")
            .with_detail(other.to_string()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::cost::{CostModel, select_card};
    use super::*;

    #[test]
    fn cached_cost_projection_prices_model_dimensions() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE _usage_report_dimension_tokens(
                    hour_index INTEGER NOT NULL,
                    repository_bucket TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    model TEXT NOT NULL,
                    provider_kind TEXT NOT NULL,
                    native_project_id TEXT NOT NULL,
                    workstream_id TEXT NOT NULL,
                    outcome_id TEXT NOT NULL,
                    phase TEXT NOT NULL,
                    activity TEXT NOT NULL,
                    provenance TEXT NOT NULL,
                    category_path TEXT NOT NULL,
                    measurement_provenance TEXT NOT NULL,
                    coverage_state TEXT NOT NULL,
                    measured_tokens INTEGER NOT NULL,
                    unknown_observations INTEGER NOT NULL,
                    observation_count INTEGER NOT NULL,
                    aggregate_overflow INTEGER NOT NULL,
                    PRIMARY KEY(hour_index,repository_bucket,thread_id,model,provider_kind,native_project_id,workstream_id,outcome_id,phase,activity,provenance,category_path,measurement_provenance,coverage_state)
                );
                INSERT INTO _usage_report_dimension_tokens VALUES
                    (1,'repo-1','thread','gpt-6-sol','openai','','','','implementation','coding','agent_declared','input_tokens','provider_reported','complete',1000,0,1,0),
                    (1,'repo-1','thread','gpt-6-sol','openai','','','','implementation','coding','agent_declared','input_tokens_details.cached_tokens','provider_reported','complete',400,0,1,0),
                    (1,'repo-1','thread','gpt-6-sol','openai','','','','implementation','coding','agent_declared','input_tokens_details.cache_write_tokens','provider_reported','complete',0,0,1,0),
                    (1,'repo-1','thread','gpt-6-sol','openai','','','','implementation','coding','agent_declared','output_tokens','provider_reported','complete',100,0,1,0),
                    (1,'repo-1','thread','gpt-6-sol','openai','','','','implementation','coding','agent_declared','total_tokens','provider_reported','complete',1100,0,1,0);",
            )
            .unwrap();
        let card = devcoordinator2_api::rate_card::RateCard {
            card_id: "test-gpt-6-sol".into(),
            version: 1,
            provider: "openai".into(),
            model_pattern: "gpt-6-sol".into(),
            processing_tier: "standard".into(),
            context_tier: "short".into(),
            effective_from_ms: 0,
            effective_to_ms: None,
            input_usd_micros_per_million: 1_000_000,
            cached_input_usd_micros_per_million: 1_000_000,
            cache_write_usd_micros_per_million: 1_000_000,
            output_usd_micros_per_million: 1_000_000,
            source_ref: "fixture".into(),
            active: true,
        };
        let mut report = SourceReport {
            phase_series: vec![BTreeMap::new()],
            token_buckets_observed: vec![false],
            bucket_coverage: vec![CoverageState::Unobserved],
            ..Default::default()
        };
        add_cached_dimension_costs(
            &connection,
            &mut report,
            &["repo-1".into()],
            3_600_000,
            7_200_000,
            &[card],
        )
        .unwrap();
        assert_eq!(report.model_request_count, 1);
        assert_eq!(report.tokens.get("total_tokens"), Some(&1_100));
        assert_eq!(report.tokens.get("input_tokens"), Some(&1_000));
        let cost = cost_from_buckets(
            report
                .activity_costs
                .get(&("implementation".into(), "coding".into()))
                .unwrap(),
        );
        assert_eq!(cost.status, "complete");
        assert_eq!(cost.estimated_usd_micros, Some(1_100));
        assert_eq!(cost.model_requests, Some(1));
    }

    #[test]
    fn api_equivalent_cost_uses_mutually_exclusive_standard_token_components() {
        let mut buckets = CostBuckets::default();
        buckets.models.insert(
            "gpt-6-sol".into(),
            CostModel {
                amounts: [
                    1_300_000_000_000,
                    50_000_000_000,
                    250_000_000_000,
                    500_000_000_000,
                ],
                known_components: [true, true, true, true],
                cards: BTreeMap::from([(
                    "openai-standard-gpt-6-sol@1".into(),
                    devcoordinator2_api::rate_card::RateCard {
                        card_id: "openai-standard-gpt-6-sol".into(),
                        version: 1,
                        provider: "openai".into(),
                        model_pattern: "gpt-6-sol".into(),
                        processing_tier: "standard".into(),
                        context_tier: "short".into(),
                        effective_from_ms: 0,
                        effective_to_ms: None,
                        input_usd_micros_per_million: 2_000_000,
                        cached_input_usd_micros_per_million: 200_000,
                        cache_write_usd_micros_per_million: 2_500_000,
                        output_usd_micros_per_million: 10_000_000,
                        source_ref: "fixture".into(),
                        active: true,
                    },
                )]),
                tokens: 1_300_000,
                requests: 1,
                ..Default::default()
            },
        );
        let cost = cost_from_buckets(&buckets);
        assert_eq!(cost.status, "complete");
        assert_eq!(cost.estimated_usd_micros, Some(2_100_000));
        assert_eq!(cost.input_usd_micros, Some(1_300_000));
        assert_eq!(cost.cached_input_usd_micros, Some(50_000));
        assert_eq!(cost.cache_write_usd_micros, Some(250_000));
        assert_eq!(cost.output_usd_micros, Some(500_000));
        assert_eq!(cost.basis, "api_equivalent");
    }

    #[test]
    fn api_equivalent_cost_is_partial_for_unknown_models() {
        let mut buckets = CostBuckets::default();
        buckets.models.insert(
            "unknown-model".into(),
            CostModel {
                unknown_requests: 1,
                unknown_tokens: 10,
                tokens: 10,
                ..Default::default()
            },
        );
        let cost = cost_from_buckets(&buckets);
        assert_eq!(cost.status, "unavailable");
        assert_eq!(cost.estimated_usd_micros, None);
        assert!(cost.unknown_requests.is_some_and(|unknown| unknown > 0));
        assert_eq!(
            cost.unknown_observations, None,
            "the local estimator records request gaps, not source observation counts"
        );
    }

    #[test]
    fn api_equivalent_cost_selects_the_effective_rate_card_revision() {
        let cards = vec![
            devcoordinator2_api::rate_card::RateCard {
                card_id: "standard-sol".into(),
                version: 1,
                provider: "openai".into(),
                model_pattern: "gpt-custom".into(),
                processing_tier: "standard".into(),
                context_tier: "short".into(),
                effective_from_ms: 0,
                effective_to_ms: Some(2_000),
                input_usd_micros_per_million: 1,
                cached_input_usd_micros_per_million: 1,
                cache_write_usd_micros_per_million: 1,
                output_usd_micros_per_million: 1,
                source_ref: "https://example.test/v1".into(),
                active: true,
            },
            devcoordinator2_api::rate_card::RateCard {
                card_id: "standard-sol".into(),
                version: 2,
                provider: "openai".into(),
                model_pattern: "gpt-custom".into(),
                processing_tier: "standard".into(),
                context_tier: "short".into(),
                effective_from_ms: 2_000,
                effective_to_ms: None,
                input_usd_micros_per_million: 2,
                cached_input_usd_micros_per_million: 2,
                cache_write_usd_micros_per_million: 2,
                output_usd_micros_per_million: 2,
                source_ref: "https://example.test/v2".into(),
                active: true,
            },
        ];
        assert_eq!(
            select_card(&cards, "openai", "gpt-custom", 1, 1_999)
                .unwrap()
                .version,
            1
        );
        assert_eq!(
            select_card(&cards, "openai", "gpt-custom", 1, 2_000)
                .unwrap()
                .version,
            2
        );
        assert!(select_card(&cards, "openai", "other", 1, 2_000).is_none());
    }

    #[test]
    fn combining_collectors_adds_tokens_and_unions_wall_time() {
        let source = |phase: &str, tokens: u64, interval: (u64, u64)| SourceReport {
            database_schema: 4,
            taxonomy_version: 1,
            evidence: true,
            tokens: BTreeMap::from([("total_tokens".into(), i128::from(tokens))]),
            token_observations: BTreeMap::from([("complete".into(), 1)]),
            coverage_events: BTreeMap::from([("complete".into(), 1)]),
            phase_series: vec![BTreeMap::from([(phase.into(), tokens)])],
            bucket_coverage: vec![CoverageState::Complete],
            request_intervals: vec![interval],
            execution_intervals: vec![interval],
            ..SourceReport::default()
        };
        let report = combine(
            &RepositoryRecord {
                repository_id: "r1".into(),
                display_name: "Example".into(),
                root_path: "/repo".into(),
            },
            UsageRange::Hours24,
            15,
            0,
            100,
            1,
            &[
                (1, source("implementation", 100, (0, 10))),
                (2, source("testing", 50, (5, 15))),
            ],
            BTreeMap::new(),
            None,
            2,
        );
        assert_eq!(report.coverage.state, CoverageState::Complete);
        assert_eq!(report.totals.total_tokens, Some(150));
        assert_eq!(report.series[0].phases["implementation"], 100);
        assert_eq!(report.series[0].phases["testing"], 50);
        assert_eq!(report.time.execution_wall.measured_ms, 15);

        // Component adjustments use their signed range; provider totals and
        // cache writes keep the full unsigned range. Overflow is unavailable,
        // while an observed net zero remains a measurement.
        for (left, right, expected) in [
            (i128::from(i64::MAX), 1, None),
            (i128::from(i64::MIN), -1, None),
            (-4, 4, Some(0)),
        ] {
            let mut first = source("implementation", 100, (0, 10));
            first.tokens.insert("input_tokens".into(), left);
            let mut second = source("testing", 50, (5, 15));
            second.tokens.insert("input_tokens".into(), right);
            let report = combine(
                &RepositoryRecord {
                    repository_id: "r1".into(),
                    display_name: "Example".into(),
                    root_path: "/repo".into(),
                },
                UsageRange::Hours24,
                15,
                0,
                100,
                1,
                &[(1, first), (2, second)],
                BTreeMap::new(),
                None,
                2,
            );
            assert_eq!(report.totals.input_tokens, expected);
            assert_eq!(report.totals.total_tokens, Some(150));
            assert_eq!(
                report.coverage.events.get("token_quantity_overflow"),
                expected.is_none().then_some(&1)
            );
        }
        let mut first = source("implementation", u64::MAX, (0, 10));
        first.tokens.insert(
            "input_tokens_details.cache_write_tokens".into(),
            i128::from(u64::MAX),
        );
        let mut second = source("testing", 1, (5, 15));
        second
            .tokens
            .insert("input_tokens_details.cache_write_tokens".into(), 1);
        let report = combine(
            &RepositoryRecord {
                repository_id: "r1".into(),
                display_name: "Example".into(),
                root_path: "/repo".into(),
            },
            UsageRange::Hours24,
            15,
            0,
            100,
            1,
            &[(1, first), (2, second)],
            BTreeMap::new(),
            None,
            2,
        );
        assert_eq!(report.totals.total_tokens, None);
        assert_eq!(report.series[0].total_tokens, None);
        assert_eq!(report.coverage.events["token_quantity_overflow"], 1);
    }
}
