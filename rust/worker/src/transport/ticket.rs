//! An approved wrapper and its controller share one reservation. The extra
//! phases describe custody only. To every capacity consumer this is still the
//! original running queue item, with the original quiet and device demands.
use super::*;
use devcoordinator2_worker::{Health, TicketKey, TicketStep, archive};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Ready,
    Preflight,
    Claimed,
    Result,
    Received,
    Cleaned,
    Released,
    Cancelled,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ResultProof {
    sha256: String,
    bytes: u64,
    exit_code: i32,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Verification {
    worker: String,
    controller: String,
    wrapper: String,
    stage: Stage,
    result: Option<ResultProof>,
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|ch| ch.is_ascii_digit() || matches!(ch, b'a'..=b'f'))
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("transport-").is_some_and(|s| {
        s.len() == 32
            && s.bytes()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
    })
}

fn final_path(root: &Path, id: &str) -> PathBuf {
    root.join("released").join(format!("{id}.json"))
}

pub(super) fn receipt(root: &Path, id: &str) -> io::Result<Option<Entry>> {
    if !valid_id(id) {
        return Ok(None);
    }
    let path = final_path(root, id);
    if !path.try_exists()? {
        return Ok(None);
    }
    let done: Entry = load(&path)?;
    if done.claim.id != id
        || !done
            .verified
            .as_ref()
            .is_some_and(|v| matches!(v.stage, Stage::Released | Stage::Cancelled))
    {
        return Err(reject("inconsistent_ticket_receipt"));
    }
    Ok(Some(done))
}

impl Entry {
    pub(super) fn consistent(&self, worker: &str) -> bool {
        let Some(v) = &self.verified else {
            return matches!(self.phase.as_str(), "waiting" | "reserved" | "running");
        };
        valid_id(&self.claim.id)
            && v.worker == worker
            && digest(&v.controller)
            && digest(&v.wrapper)
            && v.controller != v.wrapper
            && (self.phase == "protected"
                || (matches!(self.phase.as_str(), "waiting" | "reserved")
                    && matches!(v.stage, Stage::Ready | Stage::Cancelled)))
            && match &v.result {
                None => matches!(
                    v.stage,
                    Stage::Ready | Stage::Preflight | Stage::Claimed | Stage::Cancelled
                ),
                Some(r) => {
                    digest(&r.sha256)
                        && matches!(
                            v.stage,
                            Stage::Result | Stage::Received | Stage::Cleaned | Stage::Released
                        )
                }
            }
    }

    pub(super) fn queue_phase(&self) -> &str {
        // Old residents reject this on-disk phase instead of downgrading an
        // activated hold into a ticket releasable by public queue identifiers.
        if self.phase == "protected" {
            "running"
        } else {
            &self.phase
        }
    }

    pub(super) fn live(&self) -> bool {
        self.phase == "running"
            || self
                .verified
                .as_ref()
                .is_some_and(|v| v.stage != Stage::Ready)
    }
}

fn absent(root: &Path) -> io::Result<()> {
    // A dangling link, permission error or partially removed directory is
    // positive evidence of an unresolved cleanup, never proof of absence.
    match root.symlink_metadata() {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(reject("ticket_workspace_not_absent")),
    }
}

impl Claims {
    pub fn completed(&self, id: &str) -> io::Result<bool> {
        Ok(receipt(&self.root, id)?.is_some())
    }

    pub fn reserve_ticket(
        &mut self,
        claim: TransportClaim,
        worker: String,
        controller: String,
        wrapper: String,
    ) -> io::Result<String> {
        if worker != self.worker
            || !valid_id(&claim.id)
            || !digest(&controller)
            || !digest(&wrapper)
            || controller == wrapper
            || (!claim.demand.quiet && claim.demand.exclusive.is_empty())
        {
            return Err(reject("invalid_ticket"));
        }
        self.add(
            claim,
            Some(Verification {
                worker,
                controller,
                wrapper,
                stage: Stage::Ready,
                result: None,
            }),
        )
    }

    pub fn advance(
        &mut self,
        id: &str,
        origin: &str,
        worker: &str,
        key: &TicketKey,
        step: TicketStep,
        health: &Health,
    ) -> io::Result<Reply> {
        use TicketStep as Op;
        if worker != self.worker
            || !valid_id(id)
            || key.0.len() != 32
            || !key.0.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(reject("invalid_ticket"));
        }
        // A terminal receipt is authoritative even if the second write
        // removing the queue entry was interrupted in this same resident.
        let mut entry = match receipt(&self.root, id)? {
            Some(done) => done,
            None => self
                .entries
                .get(id)
                .cloned()
                .ok_or_else(|| reject("unknown_transport"))?,
        };
        if entry.claim.origin != origin || !entry.consistent(worker) {
            return Err(reject("invalid_ticket"));
        }
        let v = entry
            .verified
            .as_mut()
            .ok_or_else(|| reject("unprotected_transport"))?;
        let proof = key.verifier();
        let authorized = match &step {
            Op::Inspect => proof == v.controller || proof == v.wrapper,
            Op::Preflight | Op::Take { .. } | Op::Result { .. } | Op::Cleaned { .. } => {
                proof == v.wrapper
            }
            _ => proof == v.controller,
        };
        if !authorized {
            return Err(reject("ticket_authentication_required"));
        }
        let before = v.stage;
        if matches!(before, Stage::Released | Stage::Cancelled) && self.entries.contains_key(id) {
            self.set(id, None)?;
        }
        let mut reply = Reply::default();
        let workspace = self.root.join(id);
        match step {
            Op::Activate => {
                if entry.phase == "reserved" && v.stage == Stage::Ready && health.accepting {
                    entry.phase = "protected".into();
                    entry.since = now();
                    entry.refreshed = entry.since;
                    self.set(id, Some(entry))?;
                    return self.status(id);
                }
                if entry.phase != "protected" || v.stage != Stage::Ready {
                    return Err(reject("not_reserved"));
                }
                return self.status(id);
            }
            Op::CancelUnstarted => {
                if !matches!(v.stage, Stage::Ready | Stage::Preflight | Stage::Cancelled) {
                    return Err(reject("ticket_already_handed_off"));
                }
                absent(&workspace)?;
                v.stage = Stage::Cancelled;
            }
            Op::Inspect => {}
            _ if entry.phase != "protected" => return Err(reject("ticket_not_active")),
            Op::Preflight => {
                if v.stage == Stage::Ready {
                    if !health.accepting {
                        return Err(reject("ticket_paused"));
                    }
                    v.stage = Stage::Preflight;
                }
                // Only this authenticated view excludes this one reservation.
                // The public queue and scheduler still see the entire demand.
                let mut view = health.clone();
                view.queue
                    .retain(|row| row.id != id || row.origin != origin);
                reply.health = Some(view);
            }
            Op::Take { demand } => {
                if demand != entry.claim.demand || v.stage == Stage::Ready {
                    return Err(reject("ticket_preflight_required"));
                }
                if v.stage == Stage::Preflight {
                    if !health.accepting {
                        return Err(reject("ticket_paused"));
                    }
                    absent(&workspace)?;
                    v.stage = Stage::Claimed;
                    reply.launch = true;
                }
            }
            Op::Result {
                sha256,
                bytes,
                exit_code,
            } => {
                let proof = ResultProof {
                    sha256,
                    bytes,
                    exit_code,
                };
                if let Some(old) = &v.result {
                    if old != &proof {
                        return Err(reject("different_ticket_result"));
                    }
                } else {
                    if v.stage != Stage::Claimed || !digest(&proof.sha256) {
                        return Err(reject("invalid_ticket_result"));
                    }
                    // Do not block the resident's scheduling loop hashing or
                    // transferring opaque payloads. Each trusted peer computes
                    // its own digest using the reviewed controller protocol.
                    archive::check_file(&workspace, "result")
                        .map_err(|_| reject("invalid_ticket_result"))?;
                    let result = workspace.join("result").symlink_metadata()?;
                    if !result.is_file() || archive::is_link(&result) || result.len() != bytes {
                        return Err(reject("invalid_ticket_result"));
                    }
                    v.result = Some(proof);
                    v.stage = Stage::Result;
                }
            }
            Op::Received { ref sha256 } | Op::Cleaned { ref sha256 } => {
                if v.result.as_ref().map(|r| &r.sha256) != Some(sha256) {
                    return Err(reject("wrong_result_digest"));
                }
                if matches!(step, Op::Received { .. }) {
                    if v.stage == Stage::Result {
                        v.stage = Stage::Received;
                    }
                } else if v.stage == Stage::Received {
                    v.stage = Stage::Cleaned;
                } else if !matches!(v.stage, Stage::Cleaned | Stage::Released) {
                    return Err(reject("ticket_receipt_required"));
                }
            }
            Op::Release => {
                if v.stage == Stage::Cleaned {
                    absent(&workspace)?;
                    v.stage = Stage::Released;
                } else if v.stage != Stage::Released {
                    return Err(reject("verified_return_required"));
                }
            }
        }
        if let Some(output) = &v.result {
            reply.result_sha256 = output.sha256.clone();
            reply.result_bytes = output.bytes;
            reply.exit_code = Some(output.exit_code);
        }
        reply.ticket = Some(entry.claim.clone());
        reply.phase = match v.stage {
            Stage::Ready => "ready",
            Stage::Preflight => "preflight",
            Stage::Claimed => "claimed",
            Stage::Result => "result",
            Stage::Received => "received",
            Stage::Cleaned => "cleaned",
            Stage::Released => "released",
            Stage::Cancelled => "cancelled",
        }
        .into();
        if v.stage != before {
            if matches!(v.stage, Stage::Released | Stage::Cancelled) {
                save(&final_path(&self.root, id), &entry)?;
                self.set(id, None)?;
            } else {
                // Commit the sole permission to launch before replying. A lost
                // reply requires inspection of the original wrapper, not replay.
                self.set(id, Some(entry))?;
            }
        }
        Ok(reply)
    }
}

// The real resident tests exercise concurrent RPCs and restart. Inject only
// the clock and CPU sample here to exercise quiet admission on a busy host.
#[cfg(test)]
#[test]
fn quiet_hold_survives_reopen_and_never_admits_an_unrelated_job() {
    use devcoordinator2_worker::{Demand, Metrics, Scheduler, fresh_id};
    let temp = tempfile::tempdir().unwrap();
    let mut claims = Claims::open(temp.path(), "worker").unwrap();
    let owner = TicketKey(fresh_id().unwrap());
    let wrapper = TicketKey(fresh_id().unwrap());
    let mut health = Health {
        worker_id: "worker".into(),
        accepting: true,
        ..Default::default()
    };
    let demand = Demand {
        quiet: true,
        exclusive: vec!["gpu".into()],
        ..Demand::default()
    };
    let claim = TransportClaim {
        id: format!("transport-{}", fresh_id().unwrap()),
        origin: "controller".into(),
        project: "fixture".into(),
        title: "measurement".into(),
        demand: demand.clone(),
    };
    let id = claims
        .reserve_ticket(claim, "worker".into(), owner.verifier(), wrapper.verifier())
        .unwrap();
    let sample = Metrics {
        cores: 8,
        memory_mb: 4096,
        available_mb: 1024,
        free_mb: 4096,
        cpu_percent: 1.,
        ..Default::default()
    };
    let mut scheduler = Scheduler::default();
    claims.extend(&mut health.queue).unwrap();
    for stamp in [1, 15, 30] {
        assert_eq!(
            scheduler.choose(stamp, &sample, &mut health.queue, true),
            None
        );
    }
    assert_eq!(
        scheduler.choose(31, &sample, &mut health.queue, true),
        Some(0)
    );
    claims.reserve(&mut health.queue[0]).unwrap();
    let action = |claims: &mut Claims, key: &TicketKey, step| {
        claims
            .advance(&id, "controller", "worker", key, step, &health)
            .unwrap()
    };
    action(&mut claims, &owner, TicketStep::Activate);
    action(&mut claims, &wrapper, TicketStep::Preflight);
    assert!(action(&mut claims, &wrapper, TicketStep::Take { demand }).launch);
    drop(claims);
    let mut claims = Claims::open(temp.path(), "worker").unwrap();
    claims.entries.get_mut(&id).unwrap().refreshed = 0;
    let mut queue = vec![QueueItem {
        id: "unrelated".into(),
        origin: "worker".into(),
        local: true,
        title: "other".into(),
        project: "fixture".into(),
        phase: "waiting".into(),
        reason: String::new(),
        since: 0,
        demand: Demand::default(),
    }];
    claims.extend(&mut queue).unwrap();
    assert_eq!(queue.len(), 2);
    assert_eq!(queue[1].phase, "running");
    assert!(queue[1].demand.quiet);
    assert_eq!(queue[1].demand.exclusive, ["gpu"]);
    assert_eq!(
        Scheduler::default().choose(1000, &sample, &mut queue, true),
        None
    );
    assert_eq!(queue[0].reason, "exclusive_measurement");
}
