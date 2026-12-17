use super::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Default)]
pub(super) struct Snapshots(Arc<Mutex<BTreeMap<String, Snapshot>>>);

struct Snapshot {
    scope: String,
    usage: Arc<ReviewUsage>,
    created: Instant,
    bytes: usize,
}

const LIFETIME: Duration = Duration::from_secs(300);
const MAX_CACHE_BYTES: usize = 16 * 1024 * 1024;
const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
// The response echoes the caller's request ID. ControlPlane also attaches
// up to two generated review reminders outside the operation's result.
const RESULT_SPACE: usize =
    devcoordinator2_api::MAX_RESPONSE_BYTES - devcoordinator2_api::MAX_REQUEST_BYTES - 2 * 4096;

pub(super) struct Window {
    scope: String,
    id: String,
    created: Instant,
    limit: usize,
    offset: usize,
    activity_offset: Option<usize>,
}

impl ReviewService {
    pub(super) fn outcome_usage(
        &self,
        repository: &RepositoryRecord,
        params: &Prepare,
        deadline: Instant,
    ) -> Result<(ReviewUsage, Window), ProtocolError> {
        self.scoped_usage(repository, params, deadline, false)
    }
    pub(super) fn performance_usage(
        &self,
        repository: &RepositoryRecord,
        params: &Prepare,
        deadline: Instant,
    ) -> Result<(ReviewUsage, Window), ProtocolError> {
        self.scoped_usage(repository, params, deadline, true)
    }
    fn scoped_usage(
        &self,
        repository: &RepositoryRecord,
        params: &Prepare,
        deadline: Instant,
        tokens_only: bool,
    ) -> Result<(ReviewUsage, Window), ProtocolError> {
        let limit = params.outcome_limit.unwrap_or(8);
        if !(1..=MAX_OUTCOME_LIMIT).contains(&limit) {
            return Err(invalid(&format!(
                "Outcome limit must be between 1 and {MAX_OUTCOME_LIMIT}"
            )));
        }
        let scope = serde_json::to_string(&(
            &params.repository_id,
            &params.workstream_id,
            params.window_start_ms,
            params.window_end_ms,
            tokens_only,
        ))
        .map_err(|_| invalid("Cannot encode review scope"))?;
        if let Some(cursor) = &params.outcome_cursor {
            if cursor.len() > 96 {
                return Err(invalid("Invalid outcome cursor"));
            }
            let (id, offset) = cursor
                .split_once(':')
                .ok_or_else(|| invalid("Invalid outcome cursor"))?;
            let parse = |value: &str| {
                value
                    .parse::<usize>()
                    .map_err(|_| invalid("Invalid outcome cursor"))
            };
            let (offset, activity_offset) = match offset.split_once(':') {
                Some((row, activity)) => (parse(row)?, Some(parse(activity)?)),
                None => (parse(offset)?, None),
            };
            let snapshots = self
                .snapshots
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let snapshot = snapshots
                .get(id)
                .filter(|snapshot| snapshot.scope == scope && snapshot.created.elapsed() < LIFETIME)
                .ok_or_else(|| {
                    invalid("Outcome cursor expired or changed scope; start a new first page")
                })?;
            let usage = Arc::clone(&snapshot.usage);
            let created = snapshot.created;
            drop(snapshots);
            if (offset == 0 && activity_offset.unwrap_or(0) == 0)
                || offset > usage.outcomes.rows.len()
                || activity_offset.is_some_and(|start| start > usage.activities.len())
                || (offset == usage.outcomes.rows.len()
                    && activity_offset.is_none_or(|start| start == usage.activities.len()))
            {
                return Err(invalid("Outcome cursor is outside the snapshot"));
            }
            return Ok((
                (*usage).clone(),
                Window {
                    scope,
                    id: id.into(),
                    created,
                    limit: limit as usize,
                    offset,
                    activity_offset,
                },
            ));
        }
        let read = if tokens_only {
            UsageService::performance_window
        } else {
            UsageService::review_window
        };
        let mut usage = read(
            &self.usage,
            repository,
            params.workstream_id.as_deref(),
            params.window_start_ms,
            params.window_end_ms,
            deadline,
        )?;
        if params.workstream_id.is_none() && usage.outcomes.totals.activities.is_empty() {
            // Repository activity rows are a measured repository summary.
            // They can fill its missing chart aggregate, but cannot
            // allocate effort to a named workstream or outcome.
            for activity in &usage.activities {
                let entry = usage
                    .outcomes
                    .totals
                    .activities
                    .entry(activity.activity.clone())
                    .or_default();
                entry.measured = entry
                    .measured
                    .checked_add(activity.total_tokens)
                    .ok_or_else(|| invalid("Usage overflow"))?;
                entry.exact = None;
            }
        }
        let ids = usage
            .outcomes
            .rows
            .iter()
            .map(|row| row.outcome_id.clone())
            .collect::<Vec<_>>();
        let repository_id = params.repository_id.clone();
        let titles = self.database.read(move |connection| {
            let mut query = connection.prepare("SELECT task_id,title,kind FROM tasks WHERE repository_id = $1 AND task_id IN (SELECT value FROM jsonb_array_elements_text($2::jsonb))")?;
            let ids = serde_json::to_string(&ids).map_err(|_| crate::database::DatabaseError::Domain(invalid("Cannot encode review outcome identities")))?;
            query.query_map(crate::database::params![repository_id, ids], |row| Ok((row.get::<_, String>(0)?, (row.get::<_, String>(1)?, row.get::<_, String>(2)?))))?
                .collect::<Result<BTreeMap<_, _>, _>>().map_err(Into::into)
        }).map_err(database_error)?;
        for row in &mut usage.outcomes.rows {
            row.title = titles
                .get(&row.outcome_id)
                .map(|(title, _)| title.chars().take(120).collect());
            row.kind = titles.get(&row.outcome_id).map(|(_, kind)| kind.clone());
            let entry = usage
                .outcomes
                .kinds
                .entry(row.kind.clone().unwrap_or_else(|| "unknown".into()))
                .or_default();
            let tokens = &row.effort.provider_total_tokens;
            entry.measured = entry
                .measured
                .checked_add(tokens.measured)
                .ok_or_else(|| invalid("Usage overflow"))?;
            entry.unknown += tokens.unknown;
        }
        for entry in usage.outcomes.kinds.values_mut() {
            entry.exact =
                (entry.unknown == 0 && !usage.coverage.has_gaps).then_some(entry.measured);
        }
        usage.outcomes.kinds.insert(
            "unattributed".into(),
            usage.outcomes.unattributed.provider_total_tokens.clone(),
        );
        usage.outcomes.rows.sort_by(|a, b| {
            b.effort
                .provider_total_tokens
                .measured
                .cmp(&a.effort.provider_total_tokens.measured)
                .then_with(|| a.outcome_id.cmp(&b.outcome_id))
                .then_with(|| a.workstream_id.cmp(&b.workstream_id))
        });
        // The review packet is sent through the bounded evidence channel;
        // retain rate-card IDs and measured components without repeating the
        // full catalog in every activity/outcome row.
        super::compact_review_cost_details(&mut usage);
        let created = Instant::now();
        let id: String = Sha256::digest(format!("{scope}:{created:?}").as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok((
            usage,
            Window {
                scope,
                id,
                created,
                limit: limit as usize,
                offset: 0,
                activity_offset: None,
            },
        ))
    }

    // Measure the actual operation result, including decisions, comparisons
    // and coverage. Only row vectors are paged. Everything else is repeated.
    pub(super) fn usage_page<T: serde::Serialize>(
        &self,
        mut result: T,
        window: Window,
        usage: impl Fn(&mut T) -> &mut ReviewUsage,
    ) -> Result<T, ProtocolError> {
        let Window {
            scope,
            id,
            created,
            limit,
            offset,
            activity_offset,
        } = window;
        let report = usage(&mut result);
        let rows = std::mem::take(&mut report.outcomes.rows);
        let activities = std::mem::take(&mut report.activities);
        // Reserve the largest possible cursor and slice metadata before
        // accounting for rows, so changing digit widths never skips a row.
        report.outcomes.next_cursor = Some(format!("{id}:{}:{}", rows.len(), activities.len()));
        report.activity_page = Some(ActivityPage {
            offset: activities.len(),
            total_rows: activities.len(),
        });
        let mut room = RESULT_SPACE.saturating_sub(size(&result)?);
        let mut start = activity_offset.unwrap_or(0);
        let mut end = offset;
        let mut activity_end = start;
        let report = usage(&mut result);
        // In the usual case, repeat the complete activity table with every
        // outcome page. A larger later outcome may need all available space.
        if offset > 0
            && activity_offset.is_none()
            && size(&activities)? + size(&rows[offset])? > room
        {
            start = activities.len();
            activity_end = start;
        }
        while activity_end < activities.len() && fits(&activities[activity_end], &mut room)? {
            activity_end += 1;
        }
        while end < rows.len() && end - offset < limit && fits(&rows[end], &mut room)? {
            end += 1;
        }
        let more = end < rows.len() || activity_end < activities.len();
        if more && end == offset && activity_end == start {
            return Err(invalid(
                "A single review entry exceeds the transport capacity",
            ));
        }
        let sliced = activity_offset.is_some()
            || start > 0
            || activity_end < activities.len()
            || (more && end == offset);
        report.activity_page = sliced.then_some(ActivityPage {
            offset: start,
            total_rows: activities.len(),
        });
        report.outcomes.next_cursor = more.then(|| {
            if sliced {
                format!("{id}:{end}:{activity_end}")
            } else {
                format!("{id}:{end}")
            }
        });
        report.outcomes.rows = rows[offset..end].to_vec();
        report.activities = activities[start..activity_end].to_vec();
        if !more || offset != 0 || activity_offset.is_some() {
            return bounded_result(result);
        }
        let mut snapshot = report.clone();
        snapshot.outcomes.rows = rows;
        snapshot.outcomes.next_cursor = None;
        snapshot.activities = activities;
        snapshot.activity_page = None;
        let bytes = size(&snapshot)?;
        if bytes > MAX_SNAPSHOT_BYTES {
            return Err(invalid(
                "Outcome snapshot exceeds the supported size; narrow the window",
            ));
        }
        let result = bounded_result(result)?;
        let mut snapshots = self
            .snapshots
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        snapshots.retain(|_, entry| entry.created.elapsed() < LIFETIME);
        while snapshots.len() >= 32
            || snapshots.values().map(|entry| entry.bytes).sum::<usize>() + bytes > MAX_CACHE_BYTES
        {
            if let Some(oldest) = snapshots
                .iter()
                .min_by_key(|(_, entry)| entry.created)
                .map(|(id, _)| id.clone())
            {
                snapshots.remove(&oldest);
            } else {
                break;
            }
        }
        snapshots.insert(
            id,
            Snapshot {
                scope,
                usage: Arc::new(snapshot),
                created,
                bytes,
            },
        );
        Ok(result)
    }
}

fn size(value: &impl serde::Serialize) -> Result<usize, ProtocolError> {
    serde_json::to_vec(value)
        .map(|wire| wire.len())
        .map_err(|_| invalid("Cannot encode review response"))
}

fn fits(row: &impl serde::Serialize, room: &mut usize) -> Result<bool, ProtocolError> {
    let Some(remaining) = room.checked_sub(size(row)? + 1) else {
        return Ok(false);
    };
    *room = remaining;
    Ok(true)
}

pub(super) fn bounded_result<T: serde::Serialize>(result: T) -> Result<T, ProtocolError> {
    if size(&result)? > RESULT_SPACE {
        return Err(invalid("Review metadata exceeds the transport capacity"));
    }
    Ok(result)
}
