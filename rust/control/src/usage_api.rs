//! Bounded consumer of CodexMulti's existing localUsage/summary contract.
//! This module never opens, migrates, or writes the producer's accounting store.
use super::*;
use devcoordinator2_api::review::ReviewUsage;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Digest;
use std::collections::VecDeque;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::sync::{Condvar, Mutex};
use tungstenite::{Message, WebSocket, protocol::WebSocketConfig};

#[path = "usage_api_intervals.rs"]
pub(super) mod intervals;

#[path = "usage_api_cost.rs"]
mod cost_wire;
#[path = "usage_api_notifications.rs"]
mod notifications;

const MAX_RESPONSE: usize = 2 * 1024 * 1024;
const MAX_REPLY_MESSAGES: usize = 64;
// A busy server can broadcast hundreds of updates during one source read.
// Bound both the number of notifications and their cumulative payload bytes.
const MAX_NOTIFICATIONS: usize = 4_096;
const MAX_NOTIFICATION_BYTES: usize = MAX_RESPONSE;
const TOKEN_HOUR_MS: u64 = 3_600_000;
// Eight Monday weeks each for the current and previous Progress periods.
const MAX_TOKEN_HOURS: u64 = 2 * 8 * 7 * 24;
const MAX_CACHED_BYTES: usize = 16 * 1024 * 1024;
const MAX_CACHED: usize = 96;
const FRESH_FOR: Duration = Duration::from_secs(5);
const RETRY_AFTER: Duration = Duration::from_secs(30);
// Normal Console retries arrive every five seconds. A cold scope that stopped
// retrying must not indefinitely prevent another scope's revalidation.
const COLD_WAITER_FOR: Duration = Duration::from_secs(15);
// The source may need more than two minutes for a real seven-day snapshot.
// Keep that one owned read alive across bounded foreground requests; closing
// its socket does not cancel the producer's scan and permits duplicate work.
const SOURCE_READ_BUDGET: Duration = Duration::from_secs(300);
const MAX_INFLIGHT_BYTES: usize = 16 * 1024 * 1024;
const MAX_PROFILE_SAMPLES: usize = 8;
const MAX_PROFILES: usize = 96;
const PROFILE_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
pub(super) const API_BUDGET: Duration = Duration::from_millis(650);

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueryProjection {
    Rich,
    Headline,
}

fn projection_key(key: String, projection: QueryProjection) -> String {
    match projection {
        QueryProjection::Rich => key,
        QueryProjection::Headline => format!("{key}:token_headline"),
    }
}

pub(super) fn is_pending(reason: &str) -> bool {
    matches!(
        reason,
        "api_refresh_pending" | "api_source_busy" | "api_busy"
    )
}

// Enforce the absolute deadline on every underlying I/O, including a peer
// that slowly streams one frame. A socket timeout alone resets on each read.
struct DeadlineStream {
    socket: UnixStream,
    deadline: Instant,
}
impl std::ops::Deref for DeadlineStream {
    type Target = UnixStream;
    fn deref(&self) -> &UnixStream {
        &self.socket
    }
}
impl io::Read for DeadlineStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        set_deadline(&self.socket, self.deadline)
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?;
        self.socket.read(buffer)
    }
}
impl io::Write for DeadlineStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        set_deadline(&self.socket, self.deadline)
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?;
        io::Write::write(&mut self.socket, buffer)
    }
    fn flush(&mut self) -> io::Result<()> {
        io::Write::flush(&mut self.socket)
    }
}

#[derive(Clone, Default)]
pub(super) struct CollectorApi(Arc<(Mutex<State>, Condvar)>);
#[derive(Default)]
struct State {
    entries: HashMap<String, Entry>,
    failed_until: HashMap<String, (Instant, String)>,
    inflight: HashMap<String, Flight>,
    cold_waiters: HashMap<String, ColdWaiter>,
    profiles: HashMap<String, ProfileHistory>,
    headline_capabilities: HashMap<PathBuf, HeadlineCapability>,
    repository_links: HashMap<(u32, PathBuf, String), ConfirmedLink>,
}
struct ConfirmedLink {
    socket: SocketIdentity,
    root: PathBuf,
    key: String,
    checked: Instant,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct SocketIdentity {
    device: u64,
    inode: u64,
    uid: u32,
}
#[derive(Clone, Copy)]
struct HeadlineCapability {
    identity: SocketIdentity,
    supports: bool,
}
struct Flight {
    source: PathBuf,
    bytes: usize,
    started: Instant,
    profile: String,
    projection: QueryProjection,
}

struct ColdWaiter {
    source: PathBuf,
    projection: QueryProjection,
    touched: Instant,
    bytes: usize,
    first_seen: Instant,
}

#[derive(Default)]
struct ProfileHistory {
    samples: VecDeque<(Instant, u64)>,
}

impl State {
    fn completed(&mut self, key: &str, pinned: bool) -> Option<SummaryRead> {
        let entry = self.entries.get_mut(key)?;
        // A pinned key includes the complete source watermark. Its result
        // cannot become fresher, and re-requesting it after the producer
        // releases the lease can only turn a valid observation into an error.
        // The caller still verifies the full snapshot, not just its key.
        if !pinned && entry.loaded.elapsed() >= FRESH_FOR {
            return None;
        }
        Some(SummaryRead {
            summary: entry.deliver(),
            refresh_reason: None,
            loading: None,
        })
    }

    fn pending_bytes(&self) -> usize {
        self.inflight
            .values()
            .map(|flight| flight.bytes)
            .chain(self.cold_waiters.values().map(|waiter| waiter.bytes))
            .sum()
    }

    fn remember_cold_waiter(&mut self, key: &str, source: &Path, projection: QueryProjection) {
        if let Some(waiter) = self.cold_waiters.get_mut(key) {
            waiter.touched = Instant::now();
            return;
        }
        let bytes = key
            .len()
            .saturating_add(source.as_os_str().len())
            .saturating_add(std::mem::size_of::<ColdWaiter>());
        if self.cold_waiters.len() < MAX_CACHED
            && bytes <= MAX_INFLIGHT_BYTES.saturating_sub(self.pending_bytes())
        {
            self.cold_waiters.insert(
                key.to_owned(),
                ColdWaiter {
                    source: source.to_owned(),
                    projection,
                    touched: Instant::now(),
                    bytes,
                    first_seen: Instant::now(),
                },
            );
        }
    }

    fn record_duration(&mut self, profile: String, duration_ms: u64) {
        let now = Instant::now();
        self.profiles.retain(|_, history| {
            history
                .samples
                .retain(|(at, _)| now.duration_since(*at) < PROFILE_RETENTION);
            !history.samples.is_empty()
        });
        if !self.profiles.contains_key(&profile)
            && self.profiles.len() >= MAX_PROFILES
            && let Some(oldest) = self
                .profiles
                .iter()
                .min_by_key(|(_, history)| history.samples.front().map(|(at, _)| *at))
                .map(|(key, _)| key.clone())
        {
            self.profiles.remove(&oldest);
        }
        let history = self.profiles.entry(profile).or_default();
        history.samples.push_back((now, duration_ms));
        while history.samples.len() > MAX_PROFILE_SAMPLES {
            history.samples.pop_front();
        }
    }

    fn median_duration(&self, profile: &str) -> (u64, u8) {
        let Some(history) = self.profiles.get(profile) else {
            return (0, 0);
        };
        let now = Instant::now();
        let mut values = history
            .samples
            .iter()
            .filter(|(at, _)| now.duration_since(*at) < PROFILE_RETENTION)
            .map(|(_, value)| *value)
            .collect::<Vec<_>>();
        values.sort_unstable();
        let samples = u8::try_from(values.len()).unwrap_or(u8::MAX);
        (values.get(values.len() / 2).copied().unwrap_or(0), samples)
    }

    fn supports_headlines(
        &mut self,
        path: &Path,
        identity: Option<SocketIdentity>,
    ) -> Option<bool> {
        let capability = self.headline_capabilities.get(path).copied()?;
        if identity == Some(capability.identity) {
            Some(capability.supports)
        } else {
            self.headline_capabilities.remove(path);
            None
        }
    }
}

fn socket_identity(path: &Path) -> Option<SocketIdentity> {
    let metadata = path.metadata().ok()?;
    Some(SocketIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
        uid: metadata.uid(),
    })
}

struct Entry {
    report: Arc<Summary>,
    loaded: Instant,
    bytes: usize,
    delivered: bool,
}

impl Entry {
    fn deliver(&mut self) -> Arc<Summary> {
        self.delivered = true;
        self.report.clone()
    }
}

pub(super) struct SummaryRead {
    summary: Arc<Summary>,
    refresh_reason: Option<String>,
    loading: Option<UsageLoading>,
}

impl std::ops::Deref for SummaryRead {
    type Target = Summary;

    fn deref(&self) -> &Self::Target {
        &self.summary
    }
}

impl SummaryRead {
    pub(super) fn require_worktree_attribution(&self) -> Result<(), String> {
        if self.report.has_worktree_attribution() {
            return Ok(());
        }
        // An older reply without proof cannot supply the requested subset
        // or replace the status of the source read that tried to refresh it.
        Err(self
            .refresh_reason
            .clone()
            .unwrap_or_else(|| "worktree_attribution_unavailable".into()))
    }

    fn cached_or_error(report: Option<Arc<Summary>>, reason: &str) -> Result<Self, String> {
        match report {
            Some(summary) => Ok(Self {
                summary,
                refresh_reason: Some(reason.into()),
                loading: None,
            }),
            None => Err(reason.into()),
        }
    }

    fn cached_with_loading(
        report: Arc<Summary>,
        reason: &str,
        loading: Option<UsageLoading>,
    ) -> Result<Self, String> {
        Ok(Self {
            summary: report,
            refresh_reason: Some(reason.into()),
            loading,
        })
    }

    pub(super) fn source_report(
        &self,
        repository: Option<&str>,
        buckets: TokenBuckets,
        worktree_keys: Option<&[String]>,
        include_unassigned: bool,
    ) -> SourceReport {
        let mut report =
            self.summary
                .source_report(repository, buckets, worktree_keys, include_unassigned);
        if let Some(snapshot) = &mut report.snapshot {
            // Display age describes this exact summary, separately from the
            // producer publication times retained in source_snapshot.
            snapshot.updated_at_ms = Some(self.summary.generated_at);
            if let Some(reason) = &self.refresh_reason {
                snapshot.refreshing |= is_pending(reason);
                snapshot.refresh_failed |= !is_pending(reason);
                if is_pending(reason) {
                    snapshot.progress_stage = Some("source_read".into());
                }
            }
        }
        if let Some(reason) = &self.refresh_reason {
            increment(&mut report.coverage_events, "api_snapshot_stale");
            increment(&mut report.coverage_events, reason);
        }
        if let Some(loading) = &self.loading {
            report.loading = Some(loading.clone());
        }
        report
    }
}

fn loading_from_state(
    state: &State,
    key: &str,
    profile: &str,
    now: Instant,
) -> Option<UsageLoading> {
    let (elapsed, state_name) = if let Some(flight) = state.inflight.get(key) {
        (now.saturating_duration_since(flight.started), "reading")
    } else if let Some(waiter) = state.cold_waiters.get(key) {
        (
            now.saturating_duration_since(waiter.first_seen),
            "waiting_for_source",
        )
    } else {
        return None;
    };
    let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    let (median, samples) = state.median_duration(profile);
    let enough = state_name == "reading" && samples >= 3;
    let (state, remaining) = if state_name == "waiting_for_source" {
        (state_name, None)
    } else if enough && elapsed_ms >= median {
        ("estimate_exceeded", None)
    } else if enough {
        (state_name, Some(median.saturating_sub(elapsed_ms)))
    } else {
        (state_name, None)
    };
    Some(UsageLoading {
        state: state.into(),
        elapsed_ms,
        estimated_remaining_ms: remaining,
        estimate_samples: if state_name == "waiting_for_source" {
            0
        } else {
            samples
        },
        estimate_basis: (enough && state_name == "reading")
            .then(|| "recent_comparable_source_reads".into()),
    })
}

fn query_key(
    source: &CodexUsageSource,
    repository: Option<&str>,
    worktree_keys: Option<&[String]>,
    include_unassigned: bool,
    start: u64,
    end: u64,
) -> String {
    format!(
        "{}:{:?}:{}:{:?}:{include_unassigned}:{start}:{end}",
        source.uid,
        source.api_socket,
        repository.unwrap_or("all"),
        worktree_keys,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "The timing profile must match the complete source query scope"
)]
fn profile_key(
    source: &CodexUsageSource,
    repository: Option<&str>,
    worktree_keys: Option<&[String]>,
    include_unassigned: bool,
    workstream: Option<&str>,
    bindings: &[crate::usage_context::Binding],
    start: u64,
    end: u64,
) -> Result<String, String> {
    let span = end.saturating_sub(start);
    let span_class = if start == 0 {
        "lifetime"
    } else if span <= 86_400_000 {
        "24h"
    } else if span <= 7 * 86_400_000 {
        "7d"
    } else if span <= 30 * 86_400_000 {
        "30d"
    } else {
        "long"
    };
    let bytes = serde_json::to_vec(&(
        source.uid,
        source
            .api_socket
            .as_ref()
            .map(|path| path.to_string_lossy()),
        repository,
        worktree_keys,
        include_unassigned,
        workstream,
        bindings,
        span_class,
        "summary",
    ))
    .map_err(|_| "work_context_unavailable")?;
    Ok(sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[expect(
    clippy::too_many_arguments,
    reason = "The cache key must retain the complete source query scope"
)]
fn full_query_key(
    source: &CodexUsageSource,
    repository: Option<&str>,
    worktree_keys: Option<&[String]>,
    include_unassigned: bool,
    workstream: Option<&str>,
    bindings: &[crate::usage_context::Binding],
    start: u64,
    end: u64,
) -> Result<String, String> {
    let revision = serde_json::to_vec(bindings).map_err(|_| "work_context_unavailable")?;
    let revision = sha2::Sha256::digest(revision)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok(format!(
        "{}:{}:{}",
        query_key(
            source,
            repository,
            worktree_keys,
            include_unassigned,
            start,
            end
        ),
        workstream.unwrap_or("all"),
        revision
    ))
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Summary {
    /// Negotiated version of the authenticated usage-v2 contract.
    #[serde(default)]
    pub contract_version: Option<u32>,
    pub report: Report,
    pub generated_at: u64,
    #[serde(default)]
    pub snapshot: Option<Snapshot>,
    /// Fresh usage-v2 identity and the exact pinned frontiers used to create
    /// this response. These values are checked together before the report is
    /// admitted into a cache or review.
    #[serde(default)]
    pub source: Option<Value>,
    /// Optional producer-side review projection. Missing bindings remain
    /// unattributed; the consumer never derives them from repository totals.
    #[serde(default)]
    pub review: Option<ReviewUsage>,
}

// A headline has a separate wire parser: rich summaries must continue to
// reject nullable counts and activity vectors rather than accepting them as
// an incomplete review. Only a negotiated headline can create Counts::Deferred.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeadlineSummary {
    contract_version: Option<u32>,
    source: Option<Value>,
    generated_at: u64,
    snapshot: Option<Snapshot>,
    report: HeadlineReport,
    summary: HeadlineNativeSummary,
    review: Value,
    work_contexts: Vec<Value>,
    operation_bindings: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeadlineNativeSummary {
    projection: String,
    counts: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeadlineReport {
    schema_version: u32,
    kind: String,
    projection: String,
    #[serde(default)]
    projection_schema_version: Option<u32>,
    database_schema_version: u64,
    taxonomy_version: i64,
    scope: Scope,
    time_range: Option<TimeRange>,
    coverage: HeadlineCoverage,
    counts: Value,
    provider_tokens: Vec<Token>,
    provider_token_hours: Option<Vec<ProviderTokenHour>>,
    provider_tokens_by_activity: Value,
    measured_execution_interval_sum_ms: Value,
    cost: Value,
    timing: Value,
    lifecycle: Value,
    context_size: Value,
    work_bindings: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeadlineCoverage {
    #[serde(flatten)]
    tokens: Coverage,
    counts: String,
    cost: String,
    timing: String,
    lifecycle: String,
    context_size: String,
    work_bindings: String,
    activity: String,
}

impl HeadlineSummary {
    fn into_summary(self) -> Result<Summary, String> {
        let r = self.report;
        if r.projection != "token_headline"
            || r.projection_schema_version
                .is_some_and(|version| version != 1)
            || self.summary.projection != "token_headline"
            || !self.summary.counts.is_null()
            || !self.review.is_null()
            || !self.work_contexts.is_empty()
            || !self.operation_bindings.is_empty()
            || [
                r.counts,
                r.provider_tokens_by_activity,
                r.measured_execution_interval_sum_ms,
                r.cost,
                r.timing,
                r.lifecycle,
                r.context_size,
                r.work_bindings,
            ]
            .iter()
            .any(|value| !value.is_null())
            || [
                &r.coverage.counts,
                &r.coverage.cost,
                &r.coverage.timing,
                &r.coverage.lifecycle,
                &r.coverage.context_size,
                &r.coverage.work_bindings,
                &r.coverage.activity,
            ]
            .iter()
            .any(|value| value.as_str() != "deferred")
        {
            return Err("api_contract_unsupported".into());
        }
        let tokens = r.provider_tokens;
        Ok(Summary {
            contract_version: self.contract_version,
            source: self.source,
            generated_at: self.generated_at,
            snapshot: self.snapshot,
            report: Report {
                projection: Some(r.projection),
                schema_version: r.schema_version,
                kind: r.kind,
                database_schema_version: r.database_schema_version,
                taxonomy_version: r.taxonomy_version,
                scope: r.scope,
                time_range: r.time_range,
                coverage: r.coverage.tokens,
                counts: Counts::Deferred,
                provider_tokens: tokens,
                provider_token_hours: r.provider_token_hours,
                provider_tokens_by_activity: Vec::new(),
                timing_by_activity: None,
                operations_by_activity: None,
                measured_execution_interval_sum_ms: None,
                cost: None,
                worktrees: Vec::new(),
                worktree_coverage: None,
            },
            review: None,
        })
    }
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Snapshot {
    #[serde(alias = "sourceWatermark")]
    pub source_watermark: Option<String>,
    #[serde(alias = "generatedAt")]
    pub generated_at: u64,
    pub freshness: String,
    #[serde(alias = "refreshId")]
    pub refresh_id: Option<String>,
    #[serde(default)]
    pub generation: Option<u64>,
    #[serde(default)]
    pub watermark: Option<u64>,
    #[serde(default)]
    pub journal_watermark: Option<u64>,
    #[serde(default)]
    pub watermark_at_ms: Option<i64>,
    #[serde(default)]
    pub updated_at_ms: Option<u64>,
    #[serde(default)]
    pub pending_entries: Option<u64>,
    #[serde(default)]
    pub pending_corrections: Option<u64>,
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Report {
    #[serde(default)]
    pub projection: Option<String>,
    pub schema_version: u32,
    pub kind: String,
    pub database_schema_version: u64,
    pub taxonomy_version: i64,
    pub scope: Scope,
    pub time_range: Option<TimeRange>,
    pub coverage: Coverage,
    pub counts: Counts,
    pub provider_tokens: Vec<Token>,
    provider_token_hours: Option<Vec<ProviderTokenHour>>,
    pub provider_tokens_by_activity: Vec<Activity>,
    timing_by_activity: Option<Vec<TimedActivity>>,
    operations_by_activity: Option<Vec<OperationActivity>>,
    #[serde(default)]
    pub measured_execution_interval_sum_ms: Option<u64>,
    #[serde(default)]
    pub cost: Option<SourceCost>,
    #[serde(default)]
    #[allow(dead_code)]
    pub worktrees: Vec<WorktreeSummary>,
    #[serde(default)]
    pub worktree_coverage: Option<WorktreeCoverage>,
}

impl Report {
    fn has_worktree_attribution(&self) -> bool {
        self.worktree_coverage.is_some() && self.coverage.state != "unavailable"
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WorktreeSummary {
    #[allow(dead_code)]
    pub worktree_key: String,
    #[allow(dead_code)]
    pub repository_key: String,
    #[allow(dead_code)]
    pub label: String,
    #[allow(dead_code)]
    pub operation_count: u64,
    #[allow(dead_code)]
    pub model_request_count: u64,
    #[allow(dead_code)]
    pub tool_count: u64,
    #[allow(dead_code)]
    pub total_tokens: Option<u64>,
    #[allow(dead_code)]
    pub unknown_token_observations: u64,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WorktreeCoverage {
    #[allow(dead_code)]
    pub assigned_operation_count: u64,
    #[allow(dead_code)]
    pub unassigned_operation_count: u64,
    #[allow(dead_code)]
    pub assigned_token_observation_count: u64,
    #[allow(dead_code)]
    pub unassigned_token_observation_count: u64,
}

#[derive(Clone)]
pub(super) struct SourceCost {
    pub basis: String,
    pub currency: String,
    pub status: String,
    pub processing_tier: String,
    has_component_prices: bool,
    pub estimated_usd_micros: Option<u64>,
    pub input_usd_micros: Option<u64>,
    pub cached_input_usd_micros: Option<u64>,
    pub cache_write_usd_micros: Option<u64>,
    pub output_usd_micros: Option<u64>,
    pub input_tokens: i64,
    pub uncached_input_tokens: i64,
    pub cached_input_tokens: i64,
    pub cache_write_tokens: u64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub provider_total_tokens: u64,
    pub cache_write_unknown_observations: u64,
    pub unknown_tokens: u64,
    pub priced_observations: u64,
    pub unknown_observations: u64,
    pub rate_card_refs: Vec<String>,
    pub unavailable_reasons: BTreeMap<String, u64>,
}

impl SourceCost {
    fn usage_cost(&self) -> UsageCost {
        let writes_known = self.cache_write_unknown_observations == 0;
        UsageCost {
            status: self.status.clone(),
            basis: self.basis.clone(),
            currency: self.currency.clone(),
            processing_tier: self.processing_tier.clone(),
            estimated_usd: self
                .estimated_usd_micros
                .map(|v| format!("{}.{:06}", v / 1_000_000, v % 1_000_000)),
            estimated_usd_micros: self.estimated_usd_micros,
            input_usd_micros: self.input_usd_micros,
            cached_input_usd_micros: self.cached_input_usd_micros,
            cache_write_usd_micros: self.cache_write_usd_micros,
            output_usd_micros: self.output_usd_micros,
            input_tokens: Some(self.input_tokens),
            cached_input_tokens: Some(self.cached_input_tokens),
            cache_write_tokens: writes_known.then_some(self.cache_write_tokens),
            uncached_input_tokens: writes_known.then_some(self.uncached_input_tokens),
            output_tokens: Some(self.output_tokens),
            reasoning_tokens: Some(self.reasoning_tokens),
            unknown_requests: None,
            unknown_tokens: self.unknown_tokens,
            unknown_observations: Some(self.unknown_observations),
            rate_card_ref: self.rate_card_refs.first().cloned(),
            rate_card_refs: self.rate_card_refs.clone(),
            model_requests: None,
            priced_requests: None,
            priced_observations: Some(self.priced_observations),
            unavailable_reasons: self.unavailable_reasons.clone(),
            matched_rate_cards: Vec::new(),
        }
    }
}
#[derive(Clone, Deserialize)]
pub(super) struct Scope {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: Option<String>,
}
#[derive(Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct TimeRange {
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProviderTokenHour {
    start_ms: u64,
    measured_tokens: u64,
    observation_count: u64,
    unknown_observations: u64,
    phases: Option<BTreeMap<String, u64>>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Coverage {
    pub state: String,
    pub has_gaps: bool,
}
#[derive(Clone)]
pub(super) enum Counts {
    Measured(MeasuredCounts),
    Deferred,
}

impl<'de> Deserialize<'de> for Counts {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        MeasuredCounts::deserialize(deserializer).map(Self::Measured)
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MeasuredCounts {
    pub operations: u64,
    pub model_requests: u64,
    pub tools: u64,
}
#[derive(Clone, Deserialize)]
#[serde(try_from = "WireToken")]
pub(super) struct Token {
    pub category: String,
    pub repository_bucket: String,
    pub measurement_provenance: String,
    pub measured_tokens: i128,
    pub exact_tokens: Option<i128>,
    pub unknown_observations: u64,
    pub observation_count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireToken {
    category: String,
    repository_bucket: String,
    measurement_provenance: String,
    measured_tokens: i128,
    exact_tokens: Option<i128>,
    unknown_observations: u64,
    observation_count: u64,
}

pub(super) fn signed_component(category: &str) -> bool {
    matches!(
        category,
        "input_tokens"
            | "input_tokens_details.cached_tokens"
            | "output_tokens"
            | "output_tokens_details.reasoning_tokens"
    )
}

impl TryFrom<WireToken> for Token {
    type Error = &'static str;
    fn try_from(value: WireToken) -> Result<Self, Self::Error> {
        let permitted = |quantity| {
            if signed_component(&value.category) {
                i64::try_from(quantity).is_ok()
            } else {
                u64::try_from(quantity).is_ok()
            }
        };
        if !permitted(value.measured_tokens)
            || value
                .exact_tokens
                .is_some_and(|quantity| !permitted(quantity))
        {
            return Err("token_quantity_invalid");
        }
        let category = if value.category == "cache_write_input_tokens" {
            "input_tokens_details.cache_write_tokens".into()
        } else {
            value.category
        };
        Ok(Self {
            category,
            repository_bucket: value.repository_bucket,
            measurement_provenance: value.measurement_provenance,
            measured_tokens: value.measured_tokens,
            exact_tokens: value.exact_tokens,
            unknown_observations: value.unknown_observations,
            observation_count: value.observation_count,
        })
    }
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Activity {
    pub phase: String,
    pub activity: String,
    pub attribution_provenance: String,
    pub measured_tokens: u64,
    pub exact_tokens: Option<u64>,
    pub unknown_observations: u64,
}

#[derive(Clone, Deserialize)]
struct TimedActivity {
    phase: Option<String>,
    activity: Option<String>,
    timing: ActivityTimes,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivityTimes {
    active_ms: OutcomeMeasurement,
    elapsed_ms: OutcomeMeasurement,
    wait_ms: OutcomeMeasurement,
    #[serde(default)]
    unknown_reasons: BTreeMap<String, u64>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OperationActivity {
    phase: Option<String>,
    activity: Option<String>,
    count: u64,
    retry_operations: Option<u64>,
    rework_operations: Option<u64>,
}

impl Report {
    fn activity_effort(&self, result: &mut SourceReport) {
        let category = |phase: &Option<String>, activity: &Option<String>| {
            (
                safe_phase(phase.as_deref().unwrap_or_default()),
                safe_label(activity.as_deref().unwrap_or_default()),
            )
        };
        for row in self.timing_by_activity.as_deref().unwrap_or_default() {
            let key = category(&row.phase, &row.activity);
            result.evidence = true;
            result.activities.entry(key.clone()).or_default();
            let mut timing = UsageActivityTiming {
                active_agent_ms: row.timing.active_ms.clone(),
                elapsed_execution_ms: row.timing.elapsed_ms.clone(),
                recorded_wait_ms: row.timing.wait_ms.clone(),
                unknown_reasons: BTreeMap::new(),
            };
            for value in [
                &mut timing.active_agent_ms,
                &mut timing.elapsed_execution_ms,
                &mut timing.recorded_wait_ms,
            ] {
                value.exact = value
                    .exact
                    .filter(|&exact| exact == value.measured && value.unknown == 0);
            }
            for (reason, count) in &row.timing.unknown_reasons {
                // Producer keys are "operation_kind:reason". Keep only
                // content-free labels, never arbitrary collector text.
                let reason = reason.split_once(':').map_or_else(
                    || safe_label(reason),
                    |(kind, name)| format!("{}:{}", safe_label(kind), safe_label(name)),
                );
                let value = timing.unknown_reasons.entry(reason).or_default();
                *value = value.saturating_add(*count);
            }
            result
                .activity_timing
                .entry(key)
                .and_modify(|previous| merge_activity_timing(previous, &timing))
                .or_insert(timing);
        }

        // The operation projection is partitioned by provenance. Its counts
        // describe the same operations as the review rows, never extra work.
        let mut operations = BTreeMap::new();
        for row in self.operations_by_activity.as_deref().unwrap_or_default() {
            let key = category(&row.phase, &row.activity);
            result.evidence |= row.count > 0;
            result.activities.entry(key.clone()).or_default();
            let count = operations.entry(key.clone()).or_insert(0_u64);
            *count = count.saturating_add(row.count);
            for (map, value) in [
                (&mut result.activity_retries, row.retry_operations),
                (&mut result.activity_rework, row.rework_operations),
            ] {
                let total = map.entry(key.clone()).or_insert(Some(0));
                *total = total.and_then(|total| total.checked_add(value?));
            }
        }
        for (key, count) in operations {
            if result
                .activity_operations
                .get(&key)
                .is_some_and(|existing| *existing != count)
            {
                result.activity_retries.remove(&key);
                result.activity_rework.remove(&key);
                increment(&mut result.coverage_events, "activity_operation_mismatch");
            } else {
                result.activity_operations.insert(key, count);
            }
        }
    }
}

impl CollectorApi {
    /// Persistent links predate checkout moves. Only a recent confirmation
    /// from this producer for this root can authorize their use.
    pub(super) fn verified_repository_key(
        &self,
        source: &CodexUsageSource,
        repository: &RepositoryRecord,
        resolve: bool,
        deadline: Instant,
        save: impl FnOnce(&str) -> Result<(), ProtocolError>,
    ) -> Result<(String, Instant), ProtocolError> {
        let path = source
            .api_socket
            .as_ref()
            .ok_or_else(|| source_error("api_not_configured"))?;
        let socket = socket_identity(path).ok_or_else(|| source_error("api_socket_unavailable"))?;
        let id = (source.uid, path.clone(), repository.repository_id.clone());
        {
            let mut state = self.0.0.lock().map_err(|_| source_error("api_busy"))?;
            if let Some(link) = state.repository_links.get(&id)
                && link.root == repository.root_path
                && link.socket == socket
                && link.checked.elapsed() < SOURCE_READ_BUDGET
            {
                return Ok((link.key.clone(), link.checked));
            }
            if !resolve {
                return Err(source_error("mapping_pending"));
            }
            // A single-lane peer may not even accept another handshake.
            if state.inflight.values().any(|flight| &flight.source == path)
                && state.supports_headlines(path, Some(socket)) != Some(true)
            {
                return Err(source_error("api_source_busy"));
            }
        }
        let key = repository_identity(
            source,
            &repository.root_path,
            deadline.min(Instant::now() + API_BUDGET),
        );
        if socket_identity(path) != Some(socket) {
            return Err(source_error("api_socket_identity_mismatch"));
        }
        let key = key.map_err(source_error)?;
        // No cache lock spans the socket call or the authority transaction.
        // A failed save must be retried from a fresh producer confirmation.
        save(&key)?;
        let mut state = self.0.0.lock().map_err(|_| source_error("api_busy"))?;
        if state.repository_links.len() >= MAX_CACHED
            && !state.repository_links.contains_key(&id)
            && let Some(oldest) = state
                .repository_links
                .iter()
                .min_by_key(|(_, link)| link.checked)
                .map(|(id, _)| id.clone())
        {
            state.repository_links.remove(&oldest);
        }
        let checked = Instant::now();
        state.repository_links.insert(
            id,
            ConfirmedLink {
                socket,
                root: repository.root_path.clone(),
                key: key.clone(),
                checked,
            },
        );
        Ok((key, checked))
    }

    /// Only a negotiated, measured repository headline can substitute for
    /// missing detail. A second rich query here would repeat the failed read.
    pub(super) fn detail_headline(
        &self,
        source: &CodexUsageSource,
        repository: &str,
        start: u64,
        end: u64,
        buckets: TokenBuckets,
        deadline: Instant,
    ) -> Option<SourceReport> {
        let summary = self
            .summary_with_projection(
                source,
                Some(repository),
                None,
                true,
                None,
                &[],
                start,
                end,
                deadline,
                QueryProjection::Headline,
                true,
                None,
            )
            .ok()?;
        let report = &summary.report;
        let mut totals = report
            .provider_tokens
            .iter()
            .filter(|token| token.category == "total_tokens");
        let total = totals.next()?;
        if !matches!(report.counts, Counts::Deferred)
            || report.coverage.state != "complete"
            || report.coverage.has_gaps
            || totals.next().is_some()
            || total.observation_count == 0
            || total.exact_tokens.is_none()
            || u64::try_from(summary.snapshot.as_ref()?.watermark_at_ms?).ok()? < start
        {
            return None;
        }
        Some(summary.source_report(Some(repository), buckets, None, true))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Headline requests retain explicit exact repository scope"
    )]
    pub(super) fn summary_headline(
        &self,
        source: &CodexUsageSource,
        repository: Option<&str>,
        worktree_keys: Option<&[String]>,
        include_unassigned: bool,
        start: u64,
        end: u64,
        deadline: Instant,
    ) -> Result<SummaryRead, String> {
        self.summary_with_projection(
            source,
            repository,
            worktree_keys,
            include_unassigned,
            None,
            &[],
            start,
            end,
            deadline,
            QueryProjection::Headline,
            false,
            None,
        )
    }
    #[expect(
        clippy::too_many_arguments,
        reason = "Compatibility wrapper preserves the existing collector call shape"
    )]
    pub(super) fn summary(
        &self,
        source: &CodexUsageSource,
        repository: Option<&str>,
        worktree_keys: Option<&[String]>,
        include_unassigned: bool,
        start: u64,
        end: u64,
        deadline: Instant,
    ) -> Result<SummaryRead, String> {
        self.summary_with_workstream(
            source,
            repository,
            worktree_keys,
            include_unassigned,
            None,
            &[],
            start,
            end,
            deadline,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "This external collector API keeps its explicit scope, workstream, and time bounds"
    )]
    pub(super) fn summary_with_workstream(
        &self,
        source: &CodexUsageSource,
        repository: Option<&str>,
        worktree_keys: Option<&[String]>,
        include_unassigned: bool,
        workstream: Option<&str>,
        bindings: &[crate::usage_context::Binding],
        start: u64,
        end: u64,
        deadline: Instant,
    ) -> Result<SummaryRead, String> {
        self.summary_with_projection(
            source,
            repository,
            worktree_keys,
            include_unassigned,
            workstream,
            bindings,
            start,
            end,
            deadline,
            QueryProjection::Rich,
            false,
            None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Projection selection adds no ambiguity to exact source scope"
    )]
    fn summary_with_projection(
        &self,
        source: &CodexUsageSource,
        repository: Option<&str>,
        worktree_keys: Option<&[String]>,
        include_unassigned: bool,
        workstream: Option<&str>,
        bindings: &[crate::usage_context::Binding],
        start: u64,
        end: u64,
        deadline: Instant,
        projection: QueryProjection,
        require_headline: bool,
        expected_snapshot: Option<&str>,
    ) -> Result<SummaryRead, String> {
        let deadline = deadline.min(Instant::now() + API_BUDGET);
        let path = source.api_socket.as_ref().ok_or("api_not_configured")?;
        let mut key = projection_key(
            full_query_key(
                source,
                repository,
                worktree_keys,
                include_unassigned,
                workstream,
                bindings,
                start,
                end,
            )?,
            projection,
        );
        if let Some(expected) = expected_snapshot {
            key.push_str(":snapshot:");
            key.push_str(expected);
        }
        let profile = projection_key(
            profile_key(
                source,
                repository,
                worktree_keys,
                include_unassigned,
                workstream,
                bindings,
                start,
                end,
            )?,
            projection,
        );
        if bindings.len() > crate::usage_context::MAX_BINDINGS {
            return Err("api_contract_unsupported".into());
        }
        let request_bytes = serde_json::to_vec(bindings)
            .map_err(|_| "work_context_unavailable")?
            .len()
            .saturating_add(key.len())
            .saturating_add(source.codex_home.as_os_str().len());
        let source_identity = socket_identity(path);
        let (guard, changed) = &*self.0;
        let mut state = guard.lock().map_err(|_| "api_busy")?;
        let mut waited_for_source = false;
        loop {
            if require_headline && state.supports_headlines(path, source_identity) != Some(true) {
                return Err("api_contract_unsupported".into());
            }
            state
                .failed_until
                .retain(|_, (until, _)| *until > Instant::now());
            state
                .cold_waiters
                .retain(|_, waiter| waiter.touched.elapsed() < COLD_WAITER_FOR);
            if let Some(read) = state.completed(&key, expected_snapshot.is_some()) {
                return Ok(read);
            }
            let saved = state.entries.get_mut(&key).map(Entry::deliver);
            if let Some((_, reason)) = state.failed_until.get(&key) {
                return SummaryRead::cached_or_error(saved, reason);
            }
            if !state.inflight.contains_key(&key) {
                let known_headlines = state.supports_headlines(path, source_identity);
                let same_source = state
                    .inflight
                    .values()
                    .filter(|flight| &flight.source == path)
                    .collect::<Vec<_>>();
                let independent = |other| {
                    known_headlines == Some(true)
                        && matches!(
                            (projection, other),
                            (QueryProjection::Headline, QueryProjection::Rich)
                                | (QueryProjection::Rich, QueryProjection::Headline)
                        )
                };
                let can_share_compact =
                    same_source.len() == 1 && independent(same_source[0].projection);
                if !same_source.is_empty() && !can_share_compact {
                    if let Some(saved) = saved {
                        return SummaryRead::cached_or_error(Some(saved), "api_source_busy");
                    }
                    // Remember only bounded admission metadata, not another
                    // worker or query payload. A cold foreground continuation
                    // may claim the existing slot after this read completes.
                    #[cfg(test)]
                    let observer_notification = !state.cold_waiters.contains_key(&key);
                    state.remember_cold_waiter(&key, path, projection);
                    #[cfg(test)]
                    if observer_notification {
                        changed.notify_all();
                    }
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        return Err("api_source_busy".into());
                    };
                    waited_for_source = true;
                    let (updated, _) = changed
                        .wait_timeout(state, remaining)
                        .map_err(|_| "api_busy")?;
                    state = updated;
                    // Completion or another waiter may have changed this exact
                    // key. Recheck cache, failures and ownership under the lock.
                    continue;
                }
                if waited_for_source && Instant::now() >= deadline {
                    return SummaryRead::cached_or_error(saved, "api_source_busy");
                }
                if saved.is_some()
                    && state.cold_waiters.iter().any(|(waiting_key, waiter)| {
                        waiting_key != &key
                            && &waiter.source == path
                            && !independent(waiter.projection)
                    })
                {
                    // Yield to a cold query that actually needs this slot.
                    // A waiting compact read cannot block a negotiated rich
                    // refresh, or vice versa. Older peers share one slot.
                    return SummaryRead::cached_or_error(saved, "api_source_busy");
                }
                state.cold_waiters.remove(&key);
                let inflight_bytes = state.pending_bytes();
                if state.inflight.len() >= MAX_CACHED
                    || request_bytes > MAX_INFLIGHT_BYTES.saturating_sub(inflight_bytes)
                {
                    return SummaryRead::cached_or_error(saved, "api_busy");
                }
                state.inflight.insert(
                    key.clone(),
                    Flight {
                        source: path.clone(),
                        bytes: request_bytes,
                        started: Instant::now(),
                        profile: profile.clone(),
                        projection,
                    },
                );
                let cache = self.clone();
                let request_key = key.clone();
                let source = source.clone();
                let capability_source = source.api_socket.clone();
                let expected_snapshot = expected_snapshot.map(str::to_owned);
                let repository = repository.map(str::to_owned);
                let worktree_keys = worktree_keys.map(<[String]>::to_vec);
                let workstream = workstream.map(str::to_owned);
                let bindings = bindings.to_vec();
                let capability_cache = cache.clone();
                let capability_key = request_key.clone();
                drop(state);
                // A bounded source read may outlive this foreground request. It
                // remains owned by this exact-query cache until completion; another
                // request for the same source cannot launch a competing cold read.
                let spawned = std::thread::Builder::new()
                    .name("usage-api-refresh".into())
                    .spawn(move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            fetch(
                                &source,
                                SummaryQuery {
                                    repository: repository.as_deref(),
                                    worktree_keys: worktree_keys.as_deref(),
                                    include_unassigned,
                                    workstream: workstream.as_deref(),
                                    bindings: &bindings,
                                    start,
                                    end,
                                    projection,
                                    require_headline,
                                    expected_snapshot: expected_snapshot.as_deref(),
                                },
                                move |supports| {
                                    capability_cache.note_headline_capability(
                                        &capability_key,
                                        capability_source.as_deref(),
                                        supports,
                                    )
                                },
                                Instant::now() + SOURCE_READ_BUDGET,
                            )
                        }))
                        .unwrap_or_else(|_| Err("api_refresh_failed".into()));
                        cache.finish(request_key, result);
                    });
                if spawned.is_err() {
                    self.finish(key.clone(), Err("api_refresh_failed".into()));
                }
                state = guard.lock().map_err(|_| "api_busy")?;
            }
            if let Some(read) = state.completed(&key, expected_snapshot.is_some()) {
                return Ok(read);
            }
            if let Some((_, reason)) = state.failed_until.get(&key) {
                return SummaryRead::cached_or_error(saved, reason);
            }
            // Freshness triggers one revalidation; it does not erase a
            // completed exact-query observation before its caller can read it.
            if let Some(saved) = saved {
                return SummaryRead::cached_with_loading(
                    saved,
                    "api_refresh_pending",
                    loading_from_state(&state, &key, &profile, Instant::now()),
                );
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err("api_refresh_pending".into());
            };
            if remaining.is_zero() {
                return Err("api_refresh_pending".into());
            }
            let (updated, _) = changed
                .wait_timeout(state, remaining)
                .map_err(|_| "api_busy")?;
            state = updated;
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Loading metadata uses the same exact scope as the source request"
    )]
    pub(super) fn loading_for(
        &self,
        source: &CodexUsageSource,
        repository: Option<&str>,
        worktree_keys: Option<&[String]>,
        include_unassigned: bool,
        workstream: Option<&str>,
        bindings: &[crate::usage_context::Binding],
        start: u64,
        end: u64,
    ) -> Option<UsageLoading> {
        self.loading_for_projection(
            source,
            repository,
            worktree_keys,
            include_unassigned,
            workstream,
            bindings,
            start,
            end,
            QueryProjection::Rich,
        )
    }

    pub(super) fn headline_loading_for(
        &self,
        source: &CodexUsageSource,
        repository: Option<&str>,
        worktree_keys: Option<&[String]>,
        include_unassigned: bool,
        start: u64,
        end: u64,
    ) -> Option<UsageLoading> {
        self.loading_for_projection(
            source,
            repository,
            worktree_keys,
            include_unassigned,
            None,
            &[],
            start,
            end,
            QueryProjection::Headline,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Loading scope mirrors the selected cached projection"
    )]
    fn loading_for_projection(
        &self,
        source: &CodexUsageSource,
        repository: Option<&str>,
        worktree_keys: Option<&[String]>,
        include_unassigned: bool,
        workstream: Option<&str>,
        bindings: &[crate::usage_context::Binding],
        start: u64,
        end: u64,
        projection: QueryProjection,
    ) -> Option<UsageLoading> {
        let key = projection_key(
            full_query_key(
                source,
                repository,
                worktree_keys,
                include_unassigned,
                workstream,
                bindings,
                start,
                end,
            )
            .ok()?,
            projection,
        );
        let profile = projection_key(
            profile_key(
                source,
                repository,
                worktree_keys,
                include_unassigned,
                workstream,
                bindings,
                start,
                end,
            )
            .ok()?,
            projection,
        );
        let (state, _) = &*self.0;
        let state = state.lock().ok()?;
        loading_from_state(&state, &key, &profile, Instant::now())
    }

    /// Publish the negotiated capability as soon as the handshake completes.
    /// This lets one compact read share the source with one already-running
    /// rich read; a false or changed capability stays on the ordinary lane.
    fn note_headline_capability(&self, key: &str, path: Option<&Path>, supports: bool) -> bool {
        let (guard, changed) = &*self.0;
        let mut state = guard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let shared_rich = path.is_some_and(|path| {
            state.inflight.iter().any(|(other_key, flight)| {
                other_key != key
                    && flight.source == path
                    && flight.projection == QueryProjection::Rich
            })
        });
        if let Some(path) = path
            && let Some(identity) = socket_identity(path)
        {
            if !state.headline_capabilities.contains_key(path)
                && state.headline_capabilities.len() >= MAX_CACHED
                && let Some(evicted) = state.headline_capabilities.keys().next().cloned()
            {
                state.headline_capabilities.remove(&evicted);
            }
            state
                .headline_capabilities
                .insert(path.to_owned(), HeadlineCapability { identity, supports });
        }
        changed.notify_all();
        shared_rich
    }

    fn finish(&self, key: String, result: Result<(Summary, usize), String>) {
        let (guard, changed) = &*self.0;
        let mut state = guard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let flight = state.inflight.remove(&key);
        if let (Some(flight), Ok((summary, _))) = (&flight, &result)
            && (flight.projection == QueryProjection::Rich
                || summary.report.projection.as_deref() == Some("token_headline"))
        {
            let duration_ms =
                u64::try_from(flight.started.elapsed().as_millis()).unwrap_or(u64::MAX);
            state.record_duration(flight.profile.clone(), duration_ms);
        }
        match result {
            Ok((report, bytes)) if bytes <= MAX_CACHED_BYTES => {
                state.failed_until.remove(&key);
                // Replacement releases the previous result's budget first.
                state.entries.remove(&key);
                let now = Instant::now();
                while state.entries.len() >= MAX_CACHED
                    || state
                        .entries
                        .values()
                        .map(|entry| entry.bytes)
                        .sum::<usize>()
                        .saturating_add(bytes)
                        > MAX_CACHED_BYTES
                {
                    let oldest = state
                        .entries
                        .iter()
                        .min_by_key(|(_, entry)| {
                            // A list can sweep through more than a cacheful
                            // between a slow detail read and its continuation.
                            // Prefer evicting delivered or abandoned results.
                            // Every result is still evictable under pressure.
                            let awaiting = !entry.delivered
                                && now.duration_since(entry.loaded) < COLD_WAITER_FOR;
                            (awaiting, entry.loaded)
                        })
                        .map(|(key, _)| key.clone());
                    if let Some(oldest) = oldest {
                        state.entries.remove(&oldest);
                    } else {
                        break;
                    }
                }
                state.entries.insert(
                    key,
                    Entry {
                        report: Arc::new(report),
                        loaded: Instant::now(),
                        bytes,
                        delivered: false,
                    },
                );
            }
            result => {
                let reason = result
                    .err()
                    .unwrap_or_else(|| "api_response_too_large".into());
                let retry = if reason.ends_with("_timeout") || reason == "query_budget_exhausted" {
                    Duration::from_secs(1)
                } else {
                    RETRY_AFTER
                };
                if state.failed_until.len() >= MAX_CACHED
                    && let Some(oldest) = state
                        .failed_until
                        .iter()
                        .min_by_key(|(_, (until, _))| until)
                        .map(|(key, _)| key.clone())
                {
                    state.failed_until.remove(&oldest);
                }
                state
                    .failed_until
                    .insert(key, (Instant::now() + retry, reason));
            }
        }
        changed.notify_all();
    }

    #[cfg(test)]
    pub(super) fn expire(&self) {
        let mut state = self.0.0.lock().unwrap();
        for entry in state.entries.values_mut() {
            entry.loaded = Instant::now() - FRESH_FOR;
        }
        for (until, _) in state.failed_until.values_mut() {
            *until = Instant::now();
        }
        for waiter in state.cold_waiters.values_mut() {
            waiter.touched = Instant::now() - COLD_WAITER_FOR;
        }
    }

    #[cfg(test)]
    pub(super) fn wait_until_idle(&self, deadline: Instant) -> bool {
        let (guard, changed) = &*self.0;
        let mut state = guard.lock().unwrap();
        while !state.inflight.is_empty() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (updated, waited) = changed.wait_timeout(state, remaining).unwrap();
            state = updated;
            if waited.timed_out() && !state.inflight.is_empty() {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Copy)]
struct SummaryQuery<'a> {
    repository: Option<&'a str>,
    worktree_keys: Option<&'a [String]>,
    include_unassigned: bool,
    workstream: Option<&'a str>,
    bindings: &'a [crate::usage_context::Binding],
    start: u64,
    end: u64,
    projection: QueryProjection,
    require_headline: bool,
    expected_snapshot: Option<&'a str>,
}

fn fetch(
    source: &CodexUsageSource,
    query: SummaryQuery<'_>,
    note_capability: impl Fn(bool) -> bool,
    deadline: Instant,
) -> Result<(Summary, usize), String> {
    let identity = source.api_socket.as_deref().and_then(socket_identity);
    let result = fetch_once(source, query, &note_capability, deadline);
    if !result
        .as_ref()
        .is_err_and(|reason| reason == "api_source_busy")
    {
        return result;
    }
    // The producer explicitly refused admission. Keep just this exact
    // request in its existing slot for one retry. A foreground continuation
    // can still return pending and no cache lock spans the delay or RPC.
    if Instant::now() + API_BUDGET >= deadline {
        return Err("api_source_unavailable".into());
    }
    std::thread::sleep(API_BUDGET);
    if identity.is_none() || source.api_socket.as_deref().and_then(socket_identity) != identity {
        return Err("api_socket_identity_mismatch".into());
    }
    let query = SummaryQuery {
        require_headline: true,
        ..query
    };
    fetch_once(source, query, note_capability, deadline).map_err(|reason| {
        if reason == "api_source_busy" {
            "api_source_unavailable".into()
        } else {
            reason
        }
    })
}

fn fetch_once(
    source: &CodexUsageSource,
    query: SummaryQuery<'_>,
    note_capability: impl FnOnce(bool) -> bool,
    deadline: Instant,
) -> Result<(Summary, usize), String> {
    let SummaryQuery {
        repository,
        worktree_keys,
        include_unassigned,
        workstream,
        bindings,
        start,
        end,
        projection,
        require_headline,
        expected_snapshot,
    } = query;
    let (mut socket, supports_headlines) = connect(source, deadline)?;
    let rich_read_is_occupied = note_capability(supports_headlines);
    if projection == QueryProjection::Headline
        && !supports_headlines
        && (require_headline || rich_read_is_occupied)
    {
        // A changed or false capability cannot silently turn the compact lane
        // into a second rich query. The next ordinary retry will use the
        // single heavy lane after the existing read completes.
        return Err("api_contract_unsupported".into());
    }
    let actual_projection = if projection == QueryProjection::Headline && supports_headlines {
        QueryProjection::Headline
    } else {
        QueryProjection::Rich
    };
    let mut params = json!({"contractVersion":1,"repositoryKey":repository,"worktreeKeys":worktree_keys,
        "includeUnassigned":include_unassigned,"workstreamId":workstream,"fromAt":start,"toAt":end,
        "includeReview":actual_projection == QueryProjection::Rich,"workContextBindings":bindings});
    if let Some(expected) = expected_snapshot {
        params["expectedSnapshot"] = json!(expected);
    }
    let value = exchange(&mut socket, 2, "localUsage/summary", params, deadline)?;
    let bytes = serde_json::to_vec(&value)
        .map_err(|_| "api_contract_unsupported")?
        .len();
    let summary: Summary = match actual_projection {
        QueryProjection::Rich => {
            serde_json::from_value(value).map_err(|_| "api_contract_unsupported")?
        }
        QueryProjection::Headline => serde_json::from_value::<HeadlineSummary>(value)
            .map_err(|_| "api_contract_unsupported")?
            .into_summary()?,
    };
    match actual_projection {
        QueryProjection::Rich => validate(&summary, repository, start, end)?,
        QueryProjection::Headline => {
            validate_projection(&summary, repository, start, end, actual_projection)?
        }
    }
    if let Some(expected) = expected_snapshot
        && summary
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.source_watermark.as_deref())
            != Some(expected)
    {
        return Err("api_snapshot_inconsistent".into());
    }
    // Dropping the connection stops response delivery. The producer keeps its
    // bounded read isolated in its local worker; this consumer does not claim
    // that transport closure cancels that worker synchronously.
    Ok((summary, bytes.saturating_mul(4)))
}

fn connect(
    source: &CodexUsageSource,
    deadline: Instant,
) -> Result<(WebSocket<DeadlineStream>, bool), String> {
    let path = source.api_socket.as_ref().ok_or("api_not_configured")?;
    let metadata = path.metadata().map_err(|_| "api_socket_unavailable")?;
    if !metadata.file_type().is_socket() || metadata.uid() != source.uid {
        return Err("api_socket_identity_mismatch".into());
    }
    let budget = deadline
        .checked_duration_since(Instant::now())
        .ok_or("query_budget_exhausted")?;
    // Connect has a deadline even when the server's accept queue is full.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|_| "api_unavailable")?;
    let stream = runtime.block_on(async {
        tokio::time::timeout(budget, tokio::net::UnixStream::connect(path))
            .await
            .map_err(|_| "query_budget_exhausted")?
            .map_err(|_| "api_unavailable")?
            .into_std()
            .map_err(|_| "api_unavailable")
    })?;
    stream
        .set_nonblocking(false)
        .map_err(|_| "api_unavailable")?;
    // Bind the configured same-owner source to the actual peer, including a replaced socket.
    if peer_uid(&stream)? != source.uid {
        return Err("api_peer_identity_mismatch".into());
    }
    set_deadline(&stream, deadline)?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_RESPONSE))
        .max_frame_size(Some(MAX_RESPONSE));
    let (mut socket, _) = tungstenite::client::client_with_config(
        "ws://localhost/rpc",
        DeadlineStream {
            socket: stream,
            deadline,
        },
        Some(config),
    )
    .map_err(|error| match error {
        tungstenite::HandshakeError::Failure(error) => transport_error(&error, "handshake"),
        tungstenite::HandshakeError::Interrupted(_) => "api_handshake_incomplete".into(),
    })?;
    let initialize = exchange(
        &mut socket,
        1,
        "initialize",
        json!({
            "clientInfo":{"name":"devcoordinator2-usage","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{
                "experimentalApi":true,
                "optOutNotificationMethods":notifications::OPT_OUT_METHODS
            }
        }),
        deadline,
    )?;
    // Do not route a configured source to another account's daemon.
    if initialize.get("codexHome").and_then(Value::as_str) != source.codex_home.to_str() {
        return Err("api_source_identity_mismatch".into());
    }
    validate_capability(&initialize)?;
    let supports_headlines = initialize
        .get("localUsageAccounting")
        .and_then(|capability| capability.get("supportsTokenHeadlines"))
        .and_then(Value::as_bool)
        == Some(true);
    socket
        .send(Message::Text(
            json!({"method":"initialized"}).to_string().into(),
        ))
        .map_err(|_| "api_unavailable")?;
    Ok((socket, supports_headlines))
}

fn validate_capability(initialize: &Value) -> Result<(), String> {
    let cap = initialize
        .get("localUsageAccounting")
        .ok_or("api_contract_unsupported")?;
    let methods = cap
        .get("methods")
        .and_then(Value::as_array)
        .ok_or("api_contract_unsupported")?;
    if cap.get("version").and_then(Value::as_u64) != Some(1)
        || !cap
            .get("supportedVersions")
            .and_then(Value::as_array)
            .is_some_and(|v| v.iter().any(|v| v.as_u64() == Some(1)))
        || cap.get("storage").and_then(Value::as_str) != Some("usage-v2")
        || cap
            .get("supportsWorkContextBindings")
            .and_then(Value::as_bool)
            != Some(true)
        || cap
            .get("supportsWorkstreamOutcomes")
            .and_then(Value::as_bool)
            != Some(true)
        || ["localUsage/summary", "localUsage/repositoryIdentity"]
            .iter()
            .any(|name| !methods.iter().any(|m| m.as_str() == Some(name)))
    {
        return Err("api_contract_unsupported".into());
    }
    Ok(())
}

pub(super) fn repository_identity(
    source: &CodexUsageSource,
    path: &Path,
    deadline: Instant,
) -> Result<String, String> {
    let (mut socket, _) = connect(source, deadline)?;
    let value = exchange(
        &mut socket,
        2,
        "localUsage/repositoryIdentity",
        json!({"contractVersion":1,"path":path}),
        deadline,
    )?;
    if value.get("contractVersion").and_then(Value::as_u64) != Some(1)
        || value.get("source").and_then(Value::as_str) != Some("usage-v2")
        || value.get("formatVersion").and_then(Value::as_u64) != Some(3)
    {
        return Err("api_contract_unsupported".into());
    }
    // The producer represents an unrecognized checkout with an optional
    // identity. A malformed supplied value is a failed contract check and
    // must not masquerade as a neutral gap or be echoed in a public reason.
    match value.get("repositoryId") {
        None | Some(Value::Null) => Err("mapping_unavailable".into()),
        Some(Value::String(key)) if super::valid_repository_key(key) => Ok(key.clone()),
        Some(_) => Err("api_contract_unsupported".into()),
    }
}

#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> Result<u32, String> {
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut size,
        )
    };
    if result != 0 {
        return Err("api_unavailable".into());
    }
    Ok(credentials.uid)
}

#[cfg(target_vendor = "apple")]
fn peer_uid(stream: &UnixStream) -> Result<u32, String> {
    let mut uid = 0;
    let mut gid = 0;
    let result = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
    if result != 0 {
        return Err("api_unavailable".into());
    }
    u32::try_from(uid).map_err(|_| "api_unavailable".to_owned())
}

#[cfg(all(unix, not(any(target_os = "linux", target_vendor = "apple"))))]
fn peer_uid(_stream: &UnixStream) -> Result<u32, String> {
    Err("api_unavailable".into())
}

fn set_deadline(stream: &UnixStream, deadline: Instant) -> Result<(), String> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or("query_budget_exhausted")?;
    stream
        .set_read_timeout(Some(remaining))
        .and_then(|_| stream.set_write_timeout(Some(remaining)))
        .map_err(|_| "api_unavailable".into())
}
fn transport_error(error: &tungstenite::Error, stage: &str) -> String {
    if matches!(error, tungstenite::Error::Io(io) if matches!(io.kind(),io::ErrorKind::TimedOut|io::ErrorKind::WouldBlock))
    {
        format!("api_{stage}_timeout")
    } else {
        format!("api_{stage}_failed")
    }
}

fn is_notification(message: &Value) -> bool {
    // The app-server omits the JSON-RPC version. Requests (even with a null
    // ID), other replies and malformed envelopes keep the normal reply limit.
    message.get("id").is_none()
        && message.get("result").is_none()
        && message.get("error").is_none()
        && message
            .get("jsonrpc")
            .is_none_or(|version| version == "2.0")
        && message
            .get("method")
            .and_then(Value::as_str)
            .is_some_and(|method| !method.trim().is_empty())
        && message
            .get("params")
            .is_none_or(|params| params.is_object() || params.is_array())
}

fn exchange(
    socket: &mut WebSocket<DeadlineStream>,
    id: u64,
    method: &str,
    params: Value,
    deadline: Instant,
) -> Result<Value, String> {
    let stage = match method {
        "initialize" => "initialize",
        "localUsage/repositoryIdentity" => "identity",
        _ => "summary",
    };
    set_deadline(socket.get_ref(), deadline)?;
    socket
        .send(Message::Text(
            json!({"id":id,"method":method,"params":params})
                .to_string()
                .into(),
        ))
        .map_err(|error| transport_error(&error, stage))?;
    let mut remaining = MAX_REPLY_MESSAGES;
    let mut notifications = 0;
    let mut notification_bytes = 0;
    while remaining > 0 {
        set_deadline(socket.get_ref(), deadline)?;
        match socket
            .read()
            .map_err(|error| transport_error(&error, stage))?
        {
            Message::Text(text) => {
                let response: Value =
                    serde_json::from_str(&text).map_err(|_| "api_contract_unsupported")?;
                if response.get("id").and_then(Value::as_u64) == Some(id) {
                    return match (response.get("result"), response.get("error")) {
                        (Some(result), None) => Ok(result.clone()),
                        (None, Some(error)) => {
                            // Only recognize the producer's exact, public
                            // signals on their corresponding request. Never
                            // copy upstream text or data into reports or logs.
                            let reason = match error.get("code").and_then(Value::as_i64) {
                                Some(-32603)
                                    if method == "localUsage/summary"
                                        && params["includeReview"] == false
                                        && error["data"]["source"] == "usage-v2"
                                        && error["data"]["coverage"] == "unavailable"
                                        && error["data"]["retryable"] == true
                                        && matches!(
                                            error["data"]["reason"].as_str(),
                                            Some("reader_busy" | "snapshot_capacity_busy")
                                        ) =>
                                {
                                    "api_source_busy"
                                }
                                Some(-32603) => "api_source_unavailable",
                                Some(-32601) => "api_contract_unsupported",
                                Some(-32602)
                                    if method == "localUsage/summary"
                                        && params["expectedSnapshot"].is_string()
                                        && error["message"]
                                            == "local usage snapshot changed; restart pagination" =>
                                {
                                    "api_snapshot_expired"
                                }
                                Some(-32602) => "api_params_invalid",
                                Some(-32600 | -32700) => "api_request_invalid",
                                Some(_) => "api_source_error",
                                None => "api_contract_unsupported",
                            };
                            Err(reason.into())
                        }
                        _ => Err("api_contract_unsupported".into()),
                    };
                }
                // Opt-out is advisory. Discard broadcasts without retaining
                // their contents or restarting the absolute read deadline.
                if is_notification(&response) {
                    notifications += 1;
                    notification_bytes += text.len();
                    if notifications > MAX_NOTIFICATIONS
                        || notification_bytes > MAX_NOTIFICATION_BYTES
                    {
                        return Err("api_contract_unsupported".into());
                    }
                    continue;
                }
            }
            Message::Ping(_) | Message::Pong(_) => {}
            _ => return Err("api_contract_unsupported".into()),
        }
        remaining -= 1;
    }
    Err("api_contract_unsupported".into())
}
fn validate(
    summary: &Summary,
    repository: Option<&str>,
    start: u64,
    end: u64,
) -> Result<(), String> {
    validate_projection(summary, repository, start, end, QueryProjection::Rich)
}

// A sparse series is evidence for this exact scope and snapshot only. Do
// not publish even a prefix if its provider totals or observation counts
// disagree with the summary. Older peers can omit the series altogether.
fn valid_token_hours(
    report: &Report,
    repository: Option<&str>,
    start: u64,
    end: u64,
    projection: QueryProjection,
) -> bool {
    let Some(hours) = &report.provider_token_hours else {
        return true;
    };
    let window_hours = end.saturating_sub(start).div_ceil(TOKEN_HOUR_MS);
    if !start.is_multiple_of(TOKEN_HOUR_MS)
        || !(1..=MAX_TOKEN_HOURS).contains(&window_hours)
        || hours.len() > window_hours as usize
    {
        return false;
    }

    // The hour limit bounds each sum to at most 2,688 u64 values. Widen
    // before addition so an overflow cannot match a smaller reported total.
    let mut measured = 0i128;
    let mut observations = 0u128;
    let mut unknown = 0u128;
    let mut previous = None;
    for hour in hours {
        if !(start..end).contains(&hour.start_ms)
            || !hour.start_ms.is_multiple_of(TOKEN_HOUR_MS)
            || previous.is_some_and(|at| at >= hour.start_ms)
            || hour.observation_count == 0
            || hour.unknown_observations > hour.observation_count
            || (hour.unknown_observations == hour.observation_count && hour.measured_tokens != 0)
        {
            return false;
        }
        if let Some(phases) = &hour.phases
            && (projection == QueryProjection::Headline
                || phases.keys().any(|name| !PHASES.contains(&name.as_str()))
                || phases
                    .values()
                    .copied()
                    .try_fold(0u64, u64::checked_add)
                    .is_none_or(|sum| sum > hour.measured_tokens))
        {
            return false;
        }
        previous = Some(hour.start_ms);
        measured += i128::from(hour.measured_tokens);
        observations += u128::from(hour.observation_count);
        unknown += u128::from(hour.unknown_observations);
    }
    let mut totals = report
        .provider_tokens
        .iter()
        .filter(|token| token.category == "total_tokens");
    let Some(total) = totals.next() else {
        return hours.is_empty();
    };
    totals.next().is_none()
        && total.repository_bucket == repository.unwrap_or("all")
        && total.measurement_provenance == "provider_reported"
        && total.measured_tokens == measured
        && u128::from(total.observation_count) == observations
        && u128::from(total.unknown_observations) == unknown
        && total
            .exact_tokens
            .is_none_or(|exact| exact == measured && unknown == 0)
}

fn validate_projection(
    summary: &Summary,
    repository: Option<&str>,
    start: u64,
    end: u64,
    projection: QueryProjection,
) -> Result<(), String> {
    if summary.contract_version != Some(1)
        || summary.source.as_ref().and_then(Value::as_str) != Some("usage-v2")
        || summary.snapshot.is_none()
        || match projection {
            QueryProjection::Rich => {
                summary.review.is_none()
                    || summary
                        .review
                        .as_ref()
                        .is_some_and(|r| r.activity_page.is_some())
                    || summary.report.projection.is_some()
                    || matches!(summary.report.counts, Counts::Deferred)
            }
            QueryProjection::Headline => {
                summary.review.is_some()
                    || summary.report.projection.as_deref() != Some("token_headline")
                    || !matches!(summary.report.counts, Counts::Deferred)
            }
        }
    {
        return Err("api_contract_unsupported".into());
    }
    let r = &summary.report;
    if summary.source.is_some() && r.database_schema_version != 3 {
        return Err("api_contract_unsupported".into());
    }
    if projection == QueryProjection::Headline
        && r.provider_tokens.iter().any(|token| {
            token.repository_bucket != repository.unwrap_or("all")
                || token.measurement_provenance != "provider_reported"
                || token.exact_tokens.is_some_and(|value| {
                    value != token.measured_tokens || token.unknown_observations != 0
                })
                || token.unknown_observations > token.observation_count
        })
    {
        return Err("api_contract_unsupported".into());
    }
    if r.schema_version != 1
        || r.taxonomy_version != i64::from(SUPPORTED_TAXONOMY)
        || r.kind != "usageSummary"
        || r.time_range.as_ref()
            != Some(&TimeRange {
                start_ms: start,
                end_ms: end,
            })
        || r.scope.kind
            != if repository.is_some() {
                "repository"
            } else {
                "all"
            }
        || r.scope.id.as_deref() != repository
        || !valid_token_hours(r, repository, start, end, projection)
        || !matches!(
            r.coverage.state.as_str(),
            "complete" | "partial" | "unknown" | "unobserved" | "unavailable"
        )
    {
        return Err("api_contract_unsupported".into());
    }
    let snapshot = summary
        .snapshot
        .as_ref()
        .ok_or("api_contract_unsupported")?;
    if !matches!(
        snapshot.freshness.as_str(),
        "unknown" | "fresh" | "stale" | "refreshing" | "failed"
    ) || snapshot.source_watermark.as_ref().is_none_or(|s| {
        s.len() > 256 || !s.starts_with("usage-v2:") || s.chars().any(char::is_control)
    }) || snapshot.generation.is_none()
        || snapshot.watermark.is_none()
        || snapshot.journal_watermark.is_none()
        || snapshot.watermark_at_ms.is_none()
        || snapshot.updated_at_ms.is_none()
        || snapshot.pending_entries.is_none()
        || snapshot.pending_corrections.is_none()
        || snapshot
            .refresh_id
            .as_ref()
            .is_some_and(|s| s.len() > 256 || s.chars().any(char::is_control))
    {
        return Err("api_contract_unsupported".into());
    }
    if snapshot.journal_watermark < snapshot.watermark
        || (snapshot.generation == Some(0) && snapshot.watermark != Some(0))
        || snapshot
            .watermark_at_ms
            .is_some_and(|at| at < 0 || at as u64 > snapshot.generated_at)
        || snapshot
            .updated_at_ms
            .is_some_and(|at| at > snapshot.generated_at)
        || snapshot.generated_at > summary.generated_at
    {
        return Err("api_snapshot_inconsistent".into());
    }
    if let Some(review) = &summary.review {
        cost_wire::validate_review_costs(review)?;
    }
    if let Some(cost) = &summary.report.cost {
        let valid_tier = match cost.processing_tier.as_str() {
            tier if UsageCost::priced_tier(tier) => true,
            "unknown" => {
                cost.status == "unavailable"
                    && cost.estimated_usd_micros.is_none()
                    && !cost.has_component_prices
                    && cost.priced_observations == 0
                    && cost.rate_card_refs.is_empty()
            }
            _ => false,
        };
        if cost.basis != "api_equivalent"
            || cost.currency != "USD"
            || !valid_tier
            || !matches!(cost.status.as_str(), "complete" | "partial" | "unavailable")
            || (cost.status == "complete"
                && (cost.usage_cost().comparable_api_cost().is_none()
                    || !cost_wire::matches_provider(cost, &summary.report.provider_tokens)))
            || cost
                .rate_card_refs
                .iter()
                .any(|r| r.len() > 128 || r.chars().any(char::is_control))
            || cost.unavailable_reasons.len() > 64
            || cost.unavailable_reasons.keys().any(|reason| {
                reason.is_empty()
                    || reason.len() > 64
                    || !reason
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
            })
        {
            return Err("api_contract_unsupported".into());
        }
    }
    Ok(())
}

impl Summary {
    pub(super) fn source_report(
        &self,
        repository: Option<&str>,
        layout: TokenBuckets,
        worktree_keys: Option<&[String]>,
        include_unassigned: bool,
    ) -> SourceReport {
        let r = &self.report;
        let buckets = match layout {
            TokenBuckets::Aggregate => 1,
            TokenBuckets::Series { count, .. } => count,
        };
        let headline = matches!(r.counts, Counts::Deferred);
        let source_partial = self.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.freshness != "fresh"
                || snapshot.pending_entries.unwrap_or_default() != 0
                || snapshot.pending_corrections.unwrap_or_default() != 0
        });
        let partial =
            r.coverage.has_gaps || r.coverage.state != "complete" || (!headline && source_partial);
        let mut result = SourceReport {
            worktree_attribution: r.has_worktree_attribution(),
            supplied_execution_wall: self
                .review
                .as_ref()
                .map(|review| review.time.execution_wall.clone()),
            supplied_agent_active: self
                .review
                .as_ref()
                .map(|review| review.time.summed_agent_active.clone()),
            source_snapshot: self.snapshot.as_ref().map(|s| {
                devcoordinator2_api::results::UsageSourceSnapshot {
                    source: "usage-v2".into(),
                    contract_version: 1,
                    format_version: 3,
                    source_watermark: s.source_watermark.clone().unwrap_or_default(),
                    generated_at_ms: s.generated_at,
                    generation: s.generation.unwrap_or_default(),
                    watermark: s.watermark.unwrap_or_default(),
                    journal_watermark: s.journal_watermark.unwrap_or_default(),
                    watermark_at_ms: s
                        .watermark_at_ms
                        .and_then(|v| u64::try_from(v).ok())
                        .unwrap_or_default(),
                    updated_at_ms: s.updated_at_ms.unwrap_or_default(),
                    freshness: s.freshness.clone(),
                    pending_entries: s.pending_entries.unwrap_or_default(),
                    pending_corrections: s.pending_corrections.unwrap_or_default(),
                    refresh_id: s.refresh_id.clone(),
                    measured_execution_interval_sum_ms: r.measured_execution_interval_sum_ms,
                }
            }),
            supplied_cost: r.cost.as_ref().map(SourceCost::usage_cost),
            snapshot: Some(devcoordinator2_api::results::UsageSnapshot {
                updated_at_ms: self
                    .snapshot
                    .as_ref()
                    .and_then(|s| {
                        s.updated_at_ms
                            .or_else(|| s.watermark_at_ms.and_then(|at| u64::try_from(at).ok()))
                            .or(Some(s.generated_at))
                    })
                    .or(Some(self.generated_at)),
                refreshing: self
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.freshness == "refreshing")
                    || self.snapshot.as_ref().is_some_and(|s| {
                        s.pending_entries.unwrap_or_default() > 0
                            || s.pending_corrections.unwrap_or_default() > 0
                    }),
                refresh_failed: self
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.freshness == "failed"),
                progress_completed: None,
                progress_total: None,
                progress_stage: None,
            }),
            database_schema: u32::try_from(r.database_schema_version).unwrap_or(u32::MAX),
            taxonomy_version: u32::try_from(r.taxonomy_version).unwrap_or(u32::MAX),
            freshest_at_ms: self
                .snapshot
                .as_ref()
                .and_then(|s| {
                    s.watermark_at_ms
                        .and_then(|at| u64::try_from(at).ok())
                        .or(Some(s.generated_at))
                })
                .or(Some(self.generated_at)),
            phase_series: vec![BTreeMap::new(); buckets],
            token_buckets_observed: vec![false; buckets],
            bucket_coverage: vec![CoverageState::Unobserved; buckets],
            // Aggregated durations cannot be unioned across collectors. Do not invent intervals.
            request_unknown: self
                .review
                .as_ref()
                .map_or(1, |r| r.time.request_to_delivery.unknown_intervals),
            supplied_request_ms: self
                .review
                .as_ref()
                .map(|r| r.time.request_to_delivery.measured_ms),
            execution_unknown: u64::from(self.review.is_none()),
            agent_unknown: u64::from(self.review.is_none()),
            ..Default::default()
        };
        if source_partial && !headline {
            increment(&mut result.coverage_events, "partial");
        }
        for t in &r.provider_tokens {
            if t.measurement_provenance != "provider_reported"
                || repository.is_some_and(|key| t.repository_bucket != key)
            {
                continue;
            }
            if !TOKEN_CATEGORIES
                .iter()
                .any(|(category, _)| *category == t.category)
            {
                continue;
            }
            result.evidence |= t.observation_count > 0;
            let observed_total = t.category == "total_tokens"
                && r.provider_token_hours.is_some()
                && t.observation_count > t.unknown_observations;
            if t.observation_count > 0
                && (t.exact_tokens.is_some() || t.measured_tokens != 0 || observed_total)
            {
                add_token_quantity(
                    &mut result.tokens,
                    &mut result.unavailable_tokens,
                    &t.category,
                    t.measured_tokens,
                );
            }
            let state = if partial || t.unknown_observations > 0 || t.exact_tokens.is_none() {
                "partial"
            } else {
                "complete"
            };
            if !headline || t.category == "total_tokens" {
                *result.token_observations.entry(state.into()).or_default() += t.observation_count;
            }
        }
        {
            match &r.counts {
                Counts::Measured(counts) => {
                    result.operation_count = counts.operations;
                    result.model_request_count = counts.model_requests;
                    result.tool_count = counts.tools;
                }
                Counts::Deferred => result.counts_deferred = true,
            }
            for a in &r.provider_tokens_by_activity {
                let key = (safe_phase(&a.phase), safe_label(&a.activity));
                *result.activities.entry(key.clone()).or_default() += a.measured_tokens;
                *result
                    .activity_provenance
                    .entry((key.0, key.1, safe_label(&a.attribution_provenance)))
                    .or_default() += a.measured_tokens;
                if a.exact_tokens.is_none() || a.unknown_observations > 0 {
                    increment(&mut result.coverage_events, "partial");
                }
            }
        }
        if let Some(review) = &self.review {
            // These are repository rows even when the outcome projection is
            // workstream-scoped. The report already accounts for their tokens
            // by provenance. Attach each category's other measurements once.
            let mut seen = BTreeSet::new();
            for row in &review.activities {
                let key = (safe_phase(&row.phase), safe_label(&row.activity));
                if !seen.insert(key.clone())
                    || result
                        .activities
                        .get(&key)
                        .is_some_and(|tokens| *tokens != row.total_tokens)
                {
                    result.supplied_activity_costs.remove(&key);
                    result.activity_operations.remove(&key);
                    increment(&mut result.coverage_events, "activity_projection_mismatch");
                    continue;
                }
                if let std::collections::btree_map::Entry::Vacant(slot) =
                    result.activities.entry(key.clone())
                {
                    // A zero-token operation still contributes effort. A
                    // positive row without matching token evidence cannot
                    // establish a category price.
                    if row.total_tokens != 0 {
                        increment(&mut result.coverage_events, "activity_projection_mismatch");
                        continue;
                    }
                    slot.insert(0);
                }
                if let Some(operations) = row.operations {
                    result.activity_operations.insert(key.clone(), operations);
                }
                if !row.cost.is_empty() {
                    result.supplied_activity_costs.insert(key, row.cost.clone());
                }
            }
            for phase in &review.time.phases {
                let name = safe_phase(&phase.phase);
                let current = result.supplied_phase_ms.entry(name.clone()).or_default();
                let unknown = result.phase_unknown.entry(name).or_default();
                *unknown = unknown
                    .saturating_add(phase.unknown_intervals)
                    .max(u64::from(*current > 0 && phase.measured_ms > 0));
                *current = (*current).max(phase.measured_ms);
            }
            for outcome in &review.tools.outcomes {
                let count = result
                    .tool_outcomes
                    .entry(safe_label(&outcome.outcome))
                    .or_default();
                *count = count.saturating_add(outcome.count);
            }
            for family in &review.tools.families {
                let count = result
                    .tool_families
                    .entry(safe_label(&family.family))
                    .or_default();
                *count = count.saturating_add(family.count);
            }
        }
        r.activity_effort(&mut result);
        // The caller checks coverage before accepting filtered results.
        // A repository total alone cannot stand in for a worktree subset.
        let _ = (worktree_keys, include_unassigned);
        if buckets == 1 {
            for ((phase, _), value) in &result.activities {
                *result.phase_series[0].entry(phase.clone()).or_default() += value;
            }
            if let Some(total) = result
                .tokens
                .get("total_tokens")
                .and_then(|v| u64::try_from(*v).ok())
            {
                let classified = result.phase_series[0]
                    .values()
                    .copied()
                    .try_fold(0u64, u64::checked_add);
                match classified {
                    Some(classified) if classified <= total => {
                        *result.phase_series[0]
                            .entry("unattributed".into())
                            .or_default() += total - classified;
                    }
                    _ => {
                        result.phase_series[0] = BTreeMap::from([("unattributed".into(), total)]);
                        increment(&mut result.coverage_events, "partial");
                    }
                }
            }
            result.token_buckets_observed[0] = result.tokens.contains_key("total_tokens");
            result.bucket_coverage[0] = if partial {
                CoverageState::Partial
            } else {
                CoverageState::Complete
            };
        } else if let TokenBuckets::Series { width_ms, count } = layout
            && width_ms.is_multiple_of(TOKEN_HOUR_MS)
            && let Some(hours) = &r.provider_token_hours
            && let Some(window) = &r.time_range
            && repository.is_none_or(|key| r.scope.id.as_deref() == Some(key))
        {
            // Anchor to the requested start, including Monday weeks. The
            // final hour can be short, so deriving a width from the elapsed
            // time would move measurements across interval boundaries.
            for hour in hours {
                let Some(index) = bucket_index(hour.start_ms, window.start_ms, width_ms, count)
                else {
                    continue;
                };
                let coverage = &mut result.bucket_coverage[index];
                if partial || hour.unknown_observations != 0 {
                    *coverage = CoverageState::Partial;
                } else if *coverage == CoverageState::Unobserved {
                    *coverage = CoverageState::Complete;
                }
                if hour.observation_count == hour.unknown_observations {
                    continue;
                }
                result.token_buckets_observed[index] = true;
                let phases = &mut result.phase_series[index];
                let mut remainder = hour.measured_tokens;
                for (phase, amount) in hour.phases.iter().flatten() {
                    *phases.entry(phase.clone()).or_default() += amount;
                    remainder -= amount;
                }
                *phases.entry("unattributed".into()).or_default() += remainder;
            }
        }
        result
    }
}

/// Never add a producer estimate and a local estimate of the same source.
/// Missing components remain unknown and make the combined valuation partial.
pub(super) fn merge_costs(costs: &[UsageCost], source_gaps: bool) -> UsageCost {
    let tier = costs
        .first()
        .map_or("unknown", |cost| cost.processing_tier.as_str());
    let mut result = UsageCost {
        basis: "api_equivalent".into(),
        currency: "USD".into(),
        processing_tier: if costs.iter().any(|cost| cost.processing_tier != tier) {
            "mixed".into()
        } else {
            tier.into()
        },
        ..Default::default()
    };
    let mut partial = source_gaps;
    let mut refs = BTreeSet::new();
    let counter = |select: fn(&UsageCost) -> Option<u64>| {
        if costs.is_empty() {
            return None;
        }
        costs
            .iter()
            .try_fold(0_u64, |total, cost| total.checked_add(select(cost)?))
    };
    result.model_requests = counter(|cost| cost.model_requests);
    result.priced_requests = counter(|cost| cost.priced_requests);
    result.unknown_requests = counter(|cost| cost.unknown_requests);
    result.priced_observations = counter(|cost| cost.priced_observations);
    result.unknown_observations = counter(|cost| cost.unknown_observations);
    let mut quantity_overflow = false;
    macro_rules! sum {
        ($field:ident) => {{
            let mut amount: Option<i128> = None;
            let mut overflow = false;
            for cost in costs {
                match cost.$field {
                    Some(v) => {
                        if !overflow {
                            amount = amount.unwrap_or_default().checked_add(i128::from(v));
                            overflow = amount.is_none();
                            partial |= overflow;
                        }
                    }
                    None => partial = true,
                }
            }
            result.$field = amount.and_then(|value| value.try_into().ok());
            quantity_overflow |= overflow || (amount.is_some() && result.$field.is_none());
        }};
    }
    sum!(estimated_usd_micros);
    sum!(input_usd_micros);
    sum!(cached_input_usd_micros);
    sum!(cache_write_usd_micros);
    sum!(output_usd_micros);
    sum!(input_tokens);
    sum!(cached_input_tokens);
    sum!(cache_write_tokens);
    sum!(uncached_input_tokens);
    sum!(output_tokens);
    // Reasoning is an optional output subset, not a separate billed component.
    let reasoning = costs
        .iter()
        .filter_map(|c| c.reasoning_tokens)
        .collect::<Vec<_>>();
    result.reasoning_tokens = (!reasoning.is_empty())
        .then(|| {
            reasoning
                .iter()
                .try_fold(0i128, |total, value| total.checked_add(i128::from(*value)))
                .and_then(|value| i64::try_from(value).ok())
        })
        .flatten();
    quantity_overflow |= !reasoning.is_empty() && result.reasoning_tokens.is_none();
    for cost in costs {
        partial |= cost.status != "complete";
        result.unknown_tokens = result.unknown_tokens.saturating_add(cost.unknown_tokens);
        refs.extend(cost.rate_card_refs.clone());
        refs.extend(cost.rate_card_ref.clone());
        for card in &cost.matched_rate_cards {
            if !result.matched_rate_cards.contains(card) {
                result.matched_rate_cards.push(card.clone());
            }
        }
        merge_counts(&mut result.unavailable_reasons, &cost.unavailable_reasons);
    }
    if source_gaps {
        increment(&mut result.unavailable_reasons, "unavailable_collectors");
    }
    if quantity_overflow {
        partial = true;
        increment(&mut result.unavailable_reasons, "quantity_overflow");
    }
    result.rate_card_refs = refs.into_iter().collect();
    result.rate_card_ref = result.rate_card_refs.first().cloned();
    result.status = if result.estimated_usd_micros.is_none() {
        "unavailable"
    } else if partial {
        "partial"
    } else {
        "complete"
    }
    .into();
    result.estimated_usd = result
        .estimated_usd_micros
        .map(|v| format!("{}.{:06}", v / 1_000_000, v % 1_000_000));
    result
}

#[cfg(test)]
#[path = "usage_api_tests.rs"]
mod tests;
