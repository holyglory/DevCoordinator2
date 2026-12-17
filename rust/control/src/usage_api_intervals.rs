//! A period total alone cannot supply interval values. When retained facts
//! preclude an hourly series, request exact smaller spans and accept them as
//! a group only if they describe the same published source data.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

const UNAVAILABLE: &str = "api_interval_unavailable";

#[derive(Default, PartialEq, Eq)]
struct Evidence {
    measured: u128,
    observed: u128,
    unknown: u128,
}

fn totals(report: &Report) -> Result<Evidence, String> {
    let mut totals = report
        .provider_tokens
        .iter()
        .filter(|t| t.category == "total_tokens");
    let Some(token) = totals.next() else {
        return Ok(Evidence::default());
    };
    if totals.next().is_some()
        || (token.unknown_observations == token.observation_count && token.measured_tokens != 0)
    {
        return Err(UNAVAILABLE.into());
    }
    Ok(Evidence {
        measured: u128::try_from(token.measured_tokens).map_err(|_| UNAVAILABLE)?,
        observed: u128::from(token.observation_count),
        unknown: u128::from(token.unknown_observations),
    })
}

// A source grants a new lease for each unpinned request. The opening
// query can outlive a foreground continuation. Remember its exact identity
// until it publishes a snapshot, without retaining its summary here.
#[derive(Clone)]
struct CollectionView {
    identity: SocketIdentity,
    repository: String,
    window: (u64, u64),
    requested: Instant,
    snapshot: Option<Snapshot>,
}

#[derive(Default)]
pub(in crate::usage) struct CollectionViews {
    opened: Mutex<HashMap<(u32, PathBuf), CollectionView>>,
    rejected: AtomicBool,
    restarted: bool,
}

impl CollectionViews {
    // The producer uses the same JSON-RPC code for an expired snapshot and
    // invalid parameters. Retry one whole collection, never individual rows
    // against a different publication, and never retry a second rejection.
    pub(in crate::usage) fn restart(&self) -> Option<Arc<Self>> {
        if self.restarted || !self.rejected.load(Ordering::Acquire) {
            return None;
        }
        let mut opened = self.opened.lock().ok()?.clone();
        for view in opened.values_mut() {
            // Preserve each source's original socket identity and window.
            view.requested = Instant::now();
            view.snapshot = None;
        }
        Some(Arc::new(Self {
            opened: Mutex::new(opened),
            restarted: true,
            ..Self::default()
        }))
    }
}

impl CollectionView {
    fn opening_key(&self, source: &CodexUsageSource) -> Result<String, String> {
        let (start, end) = self.window;
        Ok(projection_key(
            full_query_key(
                source,
                Some(&self.repository),
                None,
                true,
                None,
                &[],
                start,
                end,
            )?,
            QueryProjection::Headline,
        ))
    }
}

impl CollectorApi {
    pub(in crate::usage) fn collection_headline(
        &self,
        source: &CodexUsageSource,
        views: &CollectionViews,
        repository: &str,
        start: u64,
        end: u64,
        deadline: Instant,
    ) -> Result<SummaryRead, String> {
        let path = source.api_socket.as_deref().ok_or("api_not_configured")?;
        let identity = socket_identity(path).ok_or("api_socket_unavailable")?;
        let id = (source.uid, path.to_owned());
        let deadline = deadline.min(Instant::now() + API_BUDGET);
        let current = views
            .opened
            .lock()
            .map_err(|_| "api_busy")?
            .get(&id)
            .cloned();
        if let Some(mut view) = current {
            if identity != view.identity {
                return Err("api_socket_identity_mismatch".into());
            }
            if view.window != (start, end) {
                return Err("api_snapshot_inconsistent".into());
            }
            if view.snapshot.is_none() || view.repository == repository {
                let opening = self.collection_opening(
                    source,
                    &view,
                    view.repository == repository,
                    deadline,
                )?;
                if socket_identity(path) != Some(identity) {
                    return Err("api_socket_identity_mismatch".into());
                }
                if let Some(first) = opening {
                    if view.snapshot.is_none() {
                        view.snapshot = first.snapshot.clone();
                        views
                            .opened
                            .lock()
                            .map_err(|_| "api_busy")?
                            .insert(id.clone(), view.clone());
                    }
                    // Only the opener can consume the unpinned measurement.
                    if view.repository == repository {
                        return Ok(SummaryRead {
                            summary: first,
                            refresh_reason: None,
                            loading: None,
                        });
                    }
                }
            }
            if let Some(snapshot) = &view.snapshot {
                let result =
                    self.pinned_headline(source, repository, start, end, snapshot, deadline);
                if !views.restarted
                    && result
                        .as_ref()
                        .is_err_and(|reason| reason == "api_params_invalid")
                {
                    // The unpinned opener may still be cached even though its
                    // pin was rejected. Invalidate only that exact publication.
                    let key = view.opening_key(source)?;
                    let mut state = self.0.0.lock().map_err(|_| "api_busy")?;
                    if state
                        .entries
                        .get(&key)
                        .is_some_and(|entry| entry.report.snapshot.as_ref() == Some(snapshot))
                    {
                        state.entries.remove(&key);
                    }
                    views.rejected.store(true, Ordering::Release);
                }
                return result;
            }
            // The opening read failed or negotiated legacy rich reports.
            // Neither case supplies a compact lease for another repository.
            views.opened.lock().map_err(|_| "api_busy")?.remove(&id);
        }
        let requested = Instant::now();
        let first =
            self.summary_headline(source, Some(repository), None, true, start, end, deadline);
        let pending = match &first {
            Err(reason) => reason == "api_refresh_pending",
            Ok(read) => read.refresh_reason.as_deref() == Some("api_refresh_pending"),
        };
        let snapshot = first
            .as_ref()
            .ok()
            .filter(|read| {
                matches!(read.report.counts, Counts::Deferred) && read.refresh_reason.is_none()
            })
            .map(|read| read.snapshot.clone().ok_or(UNAVAILABLE))
            .transpose()?;
        if pending || snapshot.is_some() {
            if socket_identity(path) != Some(identity) {
                return Err("api_socket_identity_mismatch".into());
            }
            views.opened.lock().map_err(|_| "api_busy")?.insert(
                id,
                CollectionView {
                    identity,
                    repository: repository.to_owned(),
                    window: (start, end),
                    requested,
                    snapshot,
                },
            );
        }
        first
    }

    // Observe the existing exact query only. A different repository must
    // never start a fresh read on behalf of the opener, or copy its totals.
    fn collection_opening(
        &self,
        source: &CodexUsageSource,
        view: &CollectionView,
        opener: bool,
        deadline: Instant,
    ) -> Result<Option<Arc<Summary>>, String> {
        let key = view.opening_key(source)?;
        let (lock, changed) = &*self.0;
        let mut state = lock.lock().map_err(|_| "api_busy")?;
        while view.snapshot.is_none() && state.inflight.contains_key(&key) {
            let wait = deadline
                .checked_duration_since(Instant::now())
                .ok_or("api_source_busy")?;
            state = changed.wait_timeout(state, wait).map_err(|_| "api_busy")?.0;
        }
        Ok(state
            .entries
            .get_mut(&key)
            .filter(|entry| {
                matches!(entry.report.report.counts, Counts::Deferred)
                    && entry.report.snapshot.is_some()
                    && view.snapshot.as_ref().map_or_else(
                        || entry.loaded >= view.requested,
                        |snapshot| entry.report.snapshot.as_ref() == Some(snapshot),
                    )
            })
            .map(|entry| {
                if opener {
                    entry.deliver()
                } else {
                    entry.report.clone()
                }
            }))
    }

    fn pinned_headline(
        &self,
        source: &CodexUsageSource,
        repository: &str,
        start: u64,
        end: u64,
        snapshot: &Snapshot,
        deadline: Instant,
    ) -> Result<SummaryRead, String> {
        let expected = snapshot.source_watermark.as_deref().ok_or(UNAVAILABLE)?;
        let part = self.summary_with_projection(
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
            Some(expected),
        )?;
        // A later response time is fine. The leased view and both of
        // its published journal frontiers must still match in full.
        if !matches!(part.report.counts, Counts::Deferred)
            || part.snapshot.as_ref() != Some(snapshot)
        {
            return Err("api_snapshot_inconsistent".into());
        }
        Ok(part)
    }

    pub(in crate::usage) fn progress_series(
        &self,
        source: &CodexUsageSource,
        whole: &SummaryRead,
        layout: TokenBuckets,
        deadline: Instant,
    ) -> SourceReport {
        let mut result = whole.source_report(None, layout, None, true);
        let TokenBuckets::Series { width_ms, count } = layout else {
            return result;
        };
        if !matches!(whole.report.counts, Counts::Deferred)
            || whole.report.provider_token_hours.is_some()
            || !result.evidence
            || !matches!(
                (count, width_ms / TOKEN_HOUR_MS),
                (48, 1) | (14, 24) | (16, 168)
            )
            || !width_ms.is_multiple_of(TOKEN_HOUR_MS)
        {
            return result;
        }
        let spans = self.exact_spans(source, whole, width_ms, count, deadline);
        match spans {
            Ok(spans) => {
                for (offset, span) in spans {
                    let end = offset + span.phase_series.len();
                    result.phase_series[offset..end].clone_from_slice(&span.phase_series);
                    result.token_buckets_observed[offset..end]
                        .copy_from_slice(&span.token_buckets_observed);
                    result.bucket_coverage[offset..end].clone_from_slice(&span.bucket_coverage);
                }
            }
            Err(reason) => {
                increment(&mut result.coverage_events, &reason);
                if is_pending(&reason)
                    && let Some(status) = &mut result.snapshot
                {
                    status.refreshing = true;
                    status.progress_stage = Some("source_read".into());
                }
            }
        }
        result
    }

    fn exact_spans(
        &self,
        source: &CodexUsageSource,
        whole: &SummaryRead,
        width_ms: u64,
        count: usize,
        deadline: Instant,
    ) -> Result<Vec<(usize, SourceReport)>, String> {
        let parent = &whole.report;
        let window = parent.time_range.as_ref().ok_or(UNAVAILABLE)?;
        let key = parent.scope.id.as_deref().ok_or(UNAVAILABLE)?;
        let snapshot = whole.snapshot.as_ref().ok_or(UNAVAILABLE)?;
        let socket = source.api_socket.as_deref().ok_or(UNAVAILABLE)?;
        let identity = socket_identity(socket).ok_or(UNAVAILABLE)?;
        let expected = totals(parent)?;
        if expected.observed == 0 {
            return Ok(Vec::new());
        }
        let mut sum = Evidence::default();
        let mut spans = Vec::new();
        // Visit the current chart first, then its comparison. Each step
        // either consumes a complete span or strictly reduces its length.
        let mut pending = vec![(0, count / 2), (count / 2, count)];
        while let Some((lo, hi)) = pending.pop() {
            if Instant::now() >= deadline {
                return Err("api_refresh_pending".into());
            }
            let start = window.start_ms.saturating_add(width_ms * lo as u64);
            let end = window
                .start_ms
                .saturating_add(width_ms * hi as u64)
                .min(window.end_ms);
            if start >= end {
                return Err(UNAVAILABLE.into());
            }
            let part = self.pinned_headline(source, key, start, end, snapshot, deadline)?;
            if socket_identity(socket) != Some(identity) {
                return Err(UNAVAILABLE.into());
            }
            let observed = totals(&part.report)?;
            if hi - lo > 1 && part.report.provider_token_hours.is_none() && observed.observed != 0 {
                let mid = lo + (hi - lo) / 2;
                pending.extend([(lo, mid), (mid, hi)]);
                continue;
            }
            // Each leaf is an exact UTC bucket or a checked sparse set of
            // hourly observations. Do not assign a multi-bucket aggregate
            // to a single hour, even if it is the only measured value.
            sum.measured += observed.measured;
            sum.observed += observed.observed;
            sum.unknown += observed.unknown;
            if observed.observed != 0 {
                spans.push((
                    lo,
                    part.source_report(
                        Some(key),
                        TokenBuckets::Series {
                            width_ms,
                            count: hi - lo,
                        },
                        None,
                        true,
                    ),
                ));
            }
        }
        if sum != expected {
            return Err(UNAVAILABLE.into());
        }
        Ok(spans)
    }
}
