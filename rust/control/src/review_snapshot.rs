//! Reuse a single project read. Private anonymous files keep the entire
//! category history off the heap between requests. A cursor cannot change
//! repositories, time windows or silently switch generations.
use super::*;
use std::collections::BTreeMap;
use std::io::{BufWriter, Write};
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Default)]
pub(super) struct Cache(Arc<Mutex<BTreeMap<String, Arc<Frozen>>>>);
const LIFETIME: Duration = Duration::from_secs(900);
const PAGE_BYTES: usize = 160 * 1024;
struct Frozen {
    created: Instant,
    head: SnapshotPage,
    sections: [Section; 4],
}
struct Section {
    file: std::fs::File,
    boundaries: Vec<u64>,
}
fn io_error(_: std::io::Error) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::InternalError,
        "Review snapshot storage unavailable",
    )
}
impl Section {
    fn new(rows: Vec<impl serde::Serialize>) -> Result<Self, ProtocolError> {
        let mut writer = BufWriter::new(tempfile::tempfile().map_err(io_error)?);
        let mut boundaries = vec![0];
        let mut pos = 0;
        for row in rows {
            let bytes =
                serde_json::to_vec(&row).map_err(|_| invalid("Cannot encode snapshot row"))?;
            if bytes.len() + 1 > PAGE_BYTES {
                return Err(invalid("A single review row exceeds transport capacity"));
            }
            writer.write_all(&bytes).map_err(io_error)?;
            pos += bytes.len() as u64;
            boundaries.push(pos);
        }
        writer.flush().map_err(io_error)?;
        Ok(Self {
            file: writer.into_inner().map_err(|e| io_error(e.into_error()))?,
            boundaries,
        })
    }
    fn page(&self, offset: usize, head: &mut SnapshotPage) -> Result<(), ProtocolError> {
        let start = *self
            .boundaries
            .get(offset)
            .ok_or_else(|| invalid("Invalid snapshot offset"))?;
        let mut end = offset;
        while end + 1 < self.boundaries.len()
            && (self.boundaries[end + 1] - start) as usize + end + 1 - offset <= PAGE_BYTES
        {
            end += 1;
        }
        let mut bytes = vec![0; (self.boundaries[end] - start) as usize];
        self.file
            .read_exact_at(&mut bytes, start)
            .map_err(io_error)?;
        head.rows = serde_json::Deserializer::from_slice(&bytes)
            .into_iter()
            .collect::<Result<_, _>>()
            .map_err(|_| invalid("Invalid snapshot page"))?;
        head.offset = offset;
        head.next_offset = (end + 1 < self.boundaries.len()).then_some(end);
        Ok(())
    }
}
impl ReviewService {
    pub(crate) fn snapshot(
        &self,
        p: SnapshotRequest,
        now: u64,
    ) -> Result<SnapshotPage, ProtocolError> {
        let lock = || {
            self.evidence_snapshots
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        if let Some(id) = p.snapshot_id {
            self.repository(&p.repository_id)?;
            let frozen = lock()
                .get(&id)
                .cloned()
                .filter(|f| f.created.elapsed() < LIFETIME)
                .ok_or_else(|| {
                    invalid(
                        "Snapshot expired. Restart collection with the original project and window",
                    )
                })?;
            let mut page = frozen.head.clone();
            let summary = page
                .summary
                .as_ref()
                .ok_or_else(|| invalid("Snapshot summary missing"))?;
            if summary.repository_id != p.repository_id
                || summary.window_start_ms != p.window_start_ms
                || summary.window_end_ms != p.window_end_ms
            {
                return Err(invalid("Snapshot scope changed"));
            }
            if let Some(section) = p.section {
                page.summary = None;
                page.section = Some(section);
                frozen.sections[section as usize].page(p.offset, &mut page)?;
            } else if p.offset != 0 {
                return Err(invalid("Specify the snapshot section"));
            }
            return Ok(page);
        }
        if p.offset != 0 || p.section.is_some() {
            return Err(invalid("Create the snapshot before selecting a section"));
        }
        let (mut summary, _) = self.prepare_until(
            Prepare {
                repository_id: p.repository_id,
                workstream_id: None,
                window_start_ms: p.window_start_ms,
                window_end_ms: p.window_end_ms,
                offset: 0,
                limit: 10,
                before_decision_seq: None,
                outcome_cursor: None,
                outcome_limit: None,
            },
            now,
            Instant::now() + REVIEW_USAGE_BUDGET,
            true,
        )?;
        let evidence = std::mem::take(&mut summary.evidence);
        let decisions = std::mem::take(&mut summary.standing_decisions);
        let activities = std::mem::take(&mut summary.usage.activities);
        let outcomes = std::mem::take(&mut summary.usage.outcomes.rows);
        let snapshot_id =
            crate::ids::decision_id().map_err(|_| invalid("Cannot allocate snapshot"))?;
        let head = SnapshotPage {
            snapshot_id: snapshot_id.clone(),
            summary: Some(summary),
            evidence_count: evidence.len(),
            decision_count: decisions.len(),
            activity_count: activities.len(),
            outcome_count: outcomes.len(),
            section: None,
            offset: 0,
            next_offset: None,
            rows: vec![],
        };
        let sections = [
            Section::new(evidence)?,
            Section::new(decisions)?,
            Section::new(activities)?,
            Section::new(outcomes)?,
        ];
        let mut cache = lock();
        cache.retain(|_, f| f.created.elapsed() < LIFETIME);
        while cache.len() >= 32 {
            if let Some(id) = cache
                .iter()
                .min_by_key(|(_, f)| f.created)
                .map(|(id, _)| id.clone())
            {
                cache.remove(&id);
            }
        }
        cache.insert(
            snapshot_id,
            Arc::new(Frozen {
                created: Instant::now(),
                head: head.clone(),
                sections,
            }),
        );
        Ok(head)
    }
}
