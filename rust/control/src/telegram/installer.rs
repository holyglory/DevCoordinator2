//! Consume only the fixed private reports in this daemon's admission runtime.
//! There is no wire operation that can provide a report, audience or text.
use super::*;
use crate::test_admission::installer::{self, Observation, Phase};

#[derive(Debug)]
pub(super) struct Source {
    runtime: PathBuf,
    uid: u32,
    seen: Mutex<[Option<String>; 2]>,
}

impl Source {
    pub(super) fn new(runtime: &Path, uid: u32) -> Self {
        Self {
            runtime: runtime.to_owned(),
            uid,
            seen: Mutex::default(),
        }
    }

    pub(super) fn import(&self, service: &TelegramService) -> Result<(), ProtocolError> {
        let mut seen = self
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (index, kind) in installer::CHANNELS.iter().enumerate() {
            let Some(entries) = installer::read(&self.runtime, self.uid, index) else {
                continue;
            };
            let Some(last) = entries.last() else { continue };
            if seen[index].as_ref() == Some(&last.id) {
                continue;
            }
            service.enqueue_review(
                &TelegramEvent::new(*kind),
                vec![SCOPE_SERVER.to_owned()],
                "Installer observations in time order. Recheck install maintenance-status and the active release before acting. Admission reopening does not prove a waiting request finished.".into(),
                json!({"scope":"server"}),
                &entries,
            )?;
            seen[index] = Some(last.id.clone());
        }
        Ok(())
    }
}

fn action(observation: &Observation) -> &'static str {
    match observation {
        Observation::Busy { .. } | Observation::Drain {} => {
            "Another operation blocked the request. Preserve its transaction and wait for its result."
        }
        Observation::UnknownOwner {} | Observation::StaleDrain {} => {
            "Owner unverified. Preserve the transaction and inspect its recovery evidence before retrying."
        }
        Observation::ExistingTransaction {} => {
            "The transaction directory is already in use. Preserve it and inspect recovery evidence before choosing a new one."
        }
        Observation::Checkout {} => {
            "The live checkout could not be verified against the candidate. Check the installed gateway pin and qualify the exact current commit."
        }
        Observation::Gateway {} => {
            "The gateway binding does not match its release. Check the running script and Console before a reviewed repair."
        }
        Observation::Maintenance { phase, .. } => match phase {
            Phase::Preparing | Phase::WaitingForIdle => {
                "Preparation kept admission open. Check pending deliveries and running work. Job finish times are unknown."
            }
            Phase::Draining => {
                "New starts paused while accepted jobs finish. The drain deadline does not cancel jobs."
            }
            Phase::Switching => {
                "The installer entered the switch phase. Last switch duration is an estimate only. Verify reopening separately."
            }
            Phase::Postponed => {
                "Maintenance was postponed. Verify admission and choose another window."
            }
            Phase::Failed => {
                "The installer reported a failure. Inspect recovery evidence before retrying."
            }
            Phase::Reopened | Phase::Recovered => {
                "The installer released admission. Verify the served release, pending requests and deliveries."
            }
        },
    }
}

// Commit the observation cursor and the agent's review together. A skipped
// review (disabled, filtered or unlinked) must not be replayed after relinking.
pub(super) fn advance(
    tx: &Transaction<'_>,
    kind: &str,
    entries: &[installer::Entry],
    context: &mut Value,
) -> Result<bool, DatabaseError> {
    let Some(last) = entries.last() else {
        return Ok(true);
    };
    let key = format!("telegram:{kind}");
    tx.execute(
        "INSERT INTO meta(key,value) VALUES($1,'') ON CONFLICT(key) DO NOTHING",
        [&key],
    )?;
    let cursor = tx.query_row(
        "SELECT value FROM meta WHERE key=$1 FOR UPDATE",
        [&key],
        |r| r.get::<_, String>(0),
    )?;
    if cursor == last.id {
        return Ok(false);
    }
    let start = entries
        .iter()
        .position(|e| e.id == cursor)
        .map_or(0, |i| i + 1);
    context["installer"] = Value::Array(
        entries[start..]
            .iter()
            .map(|entry| {
                json!({
                    "observed_at_ms": entry.observed_at_ms,
                    "report": entry.report,
                    "next_action": action(&entry.report.observation),
                })
            })
            .collect(),
    );
    tx.execute("UPDATE meta SET value=$2 WHERE key=$1", [&key, &last.id])?;
    Ok(true)
}
