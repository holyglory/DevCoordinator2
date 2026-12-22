//! The destination schedules these entries in the same pass as actual jobs.
//! A prepared entry can age out. A live controller owns the hold through
//! collection, including ambiguous exits and restarts, until explicit release.
use crate::store::{load, reject, save};
use devcoordinator2_worker::{QueueItem, Reply, TransportClaim, now};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

mod ticket;
use ticket::Verification;

const REFRESH_SECS: u64 = 120;

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    claim: TransportClaim,
    phase: String,
    since: u64,
    refreshed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verified: Option<Verification>,
}

pub struct Claims {
    file: PathBuf,
    root: PathBuf,
    worker: String,
    entries: BTreeMap<String, Entry>,
}

fn valid(claim: &TransportClaim, worker: &str) -> bool {
    claim
        .id
        .strip_prefix("transport-")
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        && claim.origin != worker
        && [&claim.origin, &claim.project, &claim.title]
            .into_iter()
            .all(|s| !s.trim().is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
        && claim.demand.exclusive.len() <= 32
        && claim
            .demand
            .exclusive
            .iter()
            .all(|s| !s.trim().is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
}

impl Claims {
    pub fn open(root: &Path, worker: &str) -> io::Result<Self> {
        let file = root.join("transport-claims.json");
        let mut entries: BTreeMap<String, Entry> = if file.try_exists()? {
            load(&file)?
        } else {
            BTreeMap::new()
        };
        for (id, entry) in &entries {
            if id != &entry.claim.id || !valid(&entry.claim, worker) || !entry.consistent(worker) {
                return Err(reject("inconsistent_transport_claim"));
            }
        }
        // A crash between saving the terminal receipt and removing the active
        // record must never leave a second launchable reservation.
        for id in entries.keys().cloned().collect::<Vec<_>>() {
            if let Some(done) = ticket::receipt(root, &id)? {
                if entries[&id].claim != done.claim || !done.consistent(worker) {
                    return Err(reject("inconsistent_ticket_receipt"));
                }
                entries.remove(&id);
            }
        }
        Ok(Self {
            file,
            root: root.into(),
            worker: worker.into(),
            entries,
        })
    }

    pub fn contains(&self, id: &str) -> bool {
        self.entries.contains_key(id)
    }

    fn set(&mut self, id: &str, value: Option<Entry>) -> io::Result<()> {
        let mut next = self.entries.clone();
        if let Some(value) = value {
            next.insert(id.to_owned(), value);
        } else {
            next.remove(id);
        }
        save(&self.file, &next)?;
        self.entries = next;
        Ok(())
    }

    pub fn enqueue(&mut self, claim: TransportClaim) -> io::Result<String> {
        self.add(claim, None)
    }

    fn add(&mut self, claim: TransportClaim, verified: Option<Verification>) -> io::Result<String> {
        let id = claim.id.clone();
        if !valid(&claim, &self.worker) {
            return Err(reject("invalid_transport"));
        }
        if ticket::receipt(&self.root, &id)?.is_some() {
            return Err(reject("ticket_already_released"));
        }
        if let Some(entry) = self.entries.get_mut(&id) {
            if entry.claim != claim || entry.verified != verified {
                return Err(reject("different_job"));
            }
            // Waiting and reserved entries are safe to abandon until the
            // origin explicitly activates them. No disk write per poll.
            entry.refreshed = now();
            return Ok(id);
        }
        if self.entries.len() >= 128 {
            return Err(reject("transport_queue_full"));
        }
        self.set(
            &id,
            Some(Entry {
                claim,
                verified,
                phase: "waiting".into(),
                since: now(),
                refreshed: now(),
            }),
        )?;
        Ok(id)
    }

    pub fn extend(&mut self, queue: &mut Vec<QueueItem>) -> io::Result<()> {
        if self.entries.is_empty() {
            return Ok(());
        }
        let time = now();
        let old = self.entries.len();
        self.entries
            .retain(|_, entry| entry.live() || time.saturating_sub(entry.refreshed) < REFRESH_SECS);
        if old != self.entries.len() {
            save(&self.file, &self.entries)?;
        }
        for (id, entry) in &self.entries {
            if queue.iter().any(|row| row.id == *id) {
                return Err(reject("inconsistent_transport_claim"));
            }
            queue.push(QueueItem {
                id: id.clone(),
                origin: entry.claim.origin.clone(),
                project: entry.claim.project.clone(),
                title: entry.claim.title.clone(),
                local: false,
                phase: entry.queue_phase().into(),
                reason: String::new(),
                demand: entry.claim.demand.clone(),
                since: entry.since,
            });
        }
        queue.sort_by_key(|row| row.since);
        Ok(())
    }

    pub fn reserve(&mut self, row: &mut QueueItem) -> io::Result<()> {
        let mut entry = self.entries[&row.id].clone();
        if entry.phase != "waiting" {
            return Err(reject("not_waiting"));
        }
        entry.phase = "reserved".into();
        entry.since = now();
        row.phase.clone_from(&entry.phase);
        row.since = entry.since;
        self.set(&row.id, Some(entry))
    }

    pub fn status(&self, id: &str) -> io::Result<Reply> {
        let entry = self
            .entries
            .get(id)
            .ok_or_else(|| reject("unknown_transport"))?;
        Ok(Reply {
            phase: entry.queue_phase().into(),
            ..Reply::default()
        })
    }

    pub fn activate(&mut self, id: &str, origin: &str, accepting: bool) -> io::Result<Reply> {
        let mut entry = self
            .entries
            .get(id)
            .ok_or_else(|| reject("unknown_transport"))?
            .clone();
        if entry.claim.origin != origin {
            return Err(reject("wrong_origin"));
        }
        if entry.verified.is_some() {
            return Err(reject("ticket_authentication_required"));
        }
        if entry.phase == "running" {
            return self.status(id);
        }
        if !accepting || entry.phase != "reserved" {
            return Err(reject("not_reserved"));
        }
        entry.phase = "running".into();
        entry.since = now();
        self.set(id, Some(entry))?;
        self.status(id)
    }

    pub fn release(&mut self, id: &str, origin: &str) -> io::Result<Reply> {
        if let Some(entry) = self.entries.get(id) {
            if entry.claim.origin != origin {
                return Err(reject("wrong_origin"));
            }
            if entry.verified.is_some() {
                return Err(reject("verified_return_required"));
            }
            self.set(id, None)?;
        }
        Ok(Reply {
            phase: "released".into(),
            ..Reply::default()
        })
    }
}
