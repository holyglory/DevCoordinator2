//! Optional evidence reads for `test.list`. The request never joins a thread
//! blocked on storage. Its slot stays occupied until the actual read finishes.
//! Only summaries from this page can reach the caller.

use super::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

// A single budget for the page leaves time for the lifecycle read and transport.
const PAGE_BUDGET: Duration = Duration::from_secs(4);
const PAGE_WORKERS: usize = 4;
const MAX_WORKERS: usize = 16;
const EXTRA_READERS: usize = 16;

#[cfg(test)]
type BeforeCell = Arc<dyn Fn(&File) + Send + Sync>;

#[derive(Clone)]
pub(super) struct Readers {
    pub(super) workers: Arc<Semaphore>,
    extra: Arc<Semaphore>,
    #[cfg(test)]
    pub(super) before_cell: Arc<std::sync::Mutex<Option<BeforeCell>>>,
}

impl Default for Readers {
    fn default() -> Self {
        Self {
            workers: Arc::new(Semaphore::new(MAX_WORKERS)),
            extra: Arc::new(Semaphore::new(EXTRA_READERS)),
            #[cfg(test)]
            before_cell: Default::default(),
        }
    }
}

enum Evidence {
    Current(usize, VisualEvidenceSummary),
    Earlier(usize, Result<Option<EarlierVisualEvidence>, ErrorCode>),
}

fn unavailable(code: ErrorCode) -> VisualEvidenceSummary {
    VisualEvidenceSummary {
        status: "unavailable".into(),
        bundle_count: 0,
        image_count: 0,
        issue_count: 0,
        issues_truncated: false,
        error_code: Some(code.to_string()),
    }
}

impl Readers {
    pub(super) fn enrich(&self, list: &mut TestList) {
        let deadline = Instant::now() + PAGE_BUDGET;
        let rows = Arc::new(
            list.runs
                .iter_mut()
                .map(|row| {
                    row.visual_evidence = unavailable(ErrorCode::Busy);
                    row.earlier_visual_evidence = None;
                    row.earlier_visual_evidence_error_code = Some(ErrorCode::Busy.to_string());
                    (
                        PathBuf::from(&row.worktree_path),
                        row.summary.run_id.clone(),
                    )
                })
                .collect::<Vec<_>>(),
        );
        let next = Arc::new(AtomicUsize::new(0));
        let (send, receive) = mpsc::channel();

        // Start current runs first. Report earlier evidence independently so
        // a slow history cannot discard a completed current result or vice versa.
        for _ in 0..PAGE_WORKERS.min(rows.len() * 2) {
            let Ok(slot) = self.workers.clone().try_acquire_owned() else {
                break;
            };
            let (next, rows, send, readers) =
                (next.clone(), rows.clone(), send.clone(), self.clone());
            let started = thread::Builder::new()
                .name("test-list-evidence".into())
                .spawn(move || {
                    let _slot = slot;
                    let scan = Scan::List {
                        readers: &readers,
                        deadline,
                    };
                    while !scan.expired() {
                        let job = next.fetch_add(1, Ordering::Relaxed);
                        if job >= 2 * rows.len() {
                            break;
                        }
                        let index = job % rows.len();
                        let (worktree, current) = &rows[index];
                        let result = if job < rows.len() {
                            let summary = scan
                                .summary(worktree, current)
                                .unwrap_or_else(|error| unavailable(error.code));
                            Evidence::Current(index, summary)
                        } else {
                            Evidence::Earlier(index, scan.earlier(worktree, current))
                        };
                        if scan.expired() || send.send(result).is_err() {
                            break;
                        }
                    }
                });
            if started.is_err() {
                break;
            }
        }
        drop(send);
        while let Ok(result) =
            receive.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            match result {
                Evidence::Current(index, summary) => list.runs[index].visual_evidence = summary,
                Evidence::Earlier(index, result) => {
                    let row = &mut list.runs[index];
                    row.earlier_visual_evidence_error_code =
                        result.as_ref().err().map(ToString::to_string);
                    row.earlier_visual_evidence = result.ok().flatten();
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Scan<'a> {
    Direct,
    List {
        readers: &'a Readers,
        deadline: Instant,
    },
}

impl Scan<'_> {
    pub(super) fn expired(self) -> bool {
        matches!(self, Self::List { deadline, .. } if Instant::now() >= deadline)
    }

    fn earlier(
        self,
        worktree: &Path,
        current: &str,
    ) -> Result<Option<EarlierVisualEvidence>, ErrorCode> {
        let history = crate::test_state::TestRunStore
            .read_history(worktree)
            .map_err(|_| ErrorCode::TestLogUnavailable)?;
        Ok(history
            .into_iter()
            .rev()
            .take_while(|_| !self.expired())
            .filter(|entry| entry.run_id != current)
            .find_map(|entry| {
                let evidence = self.summary(worktree, &entry.run_id).ok()?;
                (evidence.image_count > 0).then_some(EarlierVisualEvidence {
                    run_id: entry.run_id,
                    test: entry.test,
                    started_at: entry.started_at,
                    visual_evidence: evidence,
                })
            }))
    }

    pub(super) fn summary(
        self,
        worktree: &Path,
        run_id: &str,
    ) -> Result<VisualEvidenceSummary, ProtocolError> {
        validate_run_id(run_id)?;
        // Release each bundle's full projection before opening the next one.
        let mut ids = HashSet::new();
        let mut count = 0;
        let issues = TestEvidenceService::read_bundles(worktree, run_id, self, |_, images| {
            count += 1;
            ids.extend(images.into_keys());
        })?;
        Ok(VisualEvidenceSummary {
            status: availability(count),
            bundle_count: bounded_u32(count),
            image_count: bounded_u32(ids.len()),
            issue_count: bounded_u32(issues.len()),
            issues_truncated: issues.len() >= 64,
            error_code: None,
        })
    }

    // Only list workers can run probes concurrently. Keep them inside the
    // worker's lifetime, preserve cell order, and share the cap across callers.
    pub(super) fn cells<T: Send>(
        self,
        cells: &[ManifestCell],
        read: impl Fn(&ManifestCell) -> Result<T, ReadError> + Sync,
    ) -> Result<Vec<T>, ReadError> {
        let Self::List { readers, .. } = self else {
            return cells.iter().map(read).collect();
        };
        let batch = |cells: &[ManifestCell]| {
            cells
                .iter()
                .map(|source| {
                    if self.expired() {
                        return Err(ReadError::Unavailable);
                    }
                    read(source)
                })
                .collect::<Result<Vec<_>, _>>()
        };
        let extra: Vec<_> = (1..cells.len().div_ceil(16).min(8))
            .map_while(|_| readers.extra.try_acquire().ok())
            .collect();
        if extra.is_empty() {
            return batch(cells);
        }
        thread::scope(|scope| {
            let chunks = cells.chunks(cells.len().div_ceil(1 + extra.len()));
            let mut workers = Vec::new();
            let mut assigned = 0;
            for (chunk, slot) in chunks.zip(extra) {
                let batch = &batch;
                let Ok(worker) = thread::Builder::new().spawn_scoped(scope, move || {
                    let _slot = slot;
                    batch(chunk)
                }) else {
                    break;
                };
                workers.push(worker);
                assigned += chunk.len();
            }
            let remaining = batch(&cells[assigned..])?;
            let mut result = Vec::with_capacity(cells.len());
            for worker in workers {
                result.extend(worker.join().map_err(|_| ReadError::Unavailable)??);
            }
            result.extend(remaining);
            Ok(result)
        })
    }

    #[cfg(test)]
    pub(super) fn before_cell(self, directory: &File) {
        if let Self::List { readers, .. } = self {
            let probe = readers.before_cell.lock().unwrap().clone();
            if let Some(probe) = probe {
                probe(directory);
            }
        }
    }
}
