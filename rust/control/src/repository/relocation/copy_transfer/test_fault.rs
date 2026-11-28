//! Exact-fixture fault injection. This module is absent from product builds.
use super::*;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

type Faults = (BTreeSet<(String, String)>, BTreeMap<PathBuf, usize>);
fn faults() -> &'static Mutex<Faults> {
    static FAULTS: OnceLock<Mutex<Faults>> = OnceLock::new();
    FAULTS.get_or_init(|| Mutex::new((BTreeSet::new(), BTreeMap::new())))
}

pub(super) fn after_phase(stored: &StoredRelocation) -> Result<(), ProtocolError> {
    let proof = stored
        .native
        .copy_proof
        .as_ref()
        .ok_or_else(|| fail("fixture copy proof missing"))?;
    if faults()
        .lock()
        .unwrap()
        .0
        .remove(&(proof.id.clone(), format!("{:?}", proof.phase)))
    {
        return Err(fail("injected copy interruption after durable phase"));
    }
    Ok(())
}

pub(super) fn after_action(stored: &StoredRelocation, action: &str) -> Result<(), ProtocolError> {
    let proof = stored
        .native
        .copy_proof
        .as_ref()
        .ok_or_else(|| fail("fixture copy proof missing"))?;
    if faults()
        .lock()
        .unwrap()
        .0
        .remove(&(proof.id.clone(), format!("action:{action}")))
    {
        return Err(fail(
            "injected copy interruption after synchronized native action",
        ));
    }
    Ok(())
}

pub(super) fn after_unlink(path: &Path) -> Result<(), ProtocolError> {
    let mut faults = faults().lock().unwrap();
    if let Some(count) = faults.1.get_mut(path) {
        *count -= 1;
        if *count == 0 {
            faults.1.remove(path);
            return Err(fail("injected copy interruption after synchronized unlink"));
        }
    }
    Ok(())
}

pub(crate) fn phase(registry: &Registry, receipt: &api::Receipt, phase: &str) {
    let stored = registry
        .database
        .read(|connection| load_relocation(connection, &receipt.relocation_id))
        .unwrap();
    let proof = stored.native.copy_proof.unwrap();
    faults().lock().unwrap().0.insert((proof.id, phase.into()));
}

pub(crate) fn paths(registry: &Registry, receipt: &api::Receipt) -> (PathBuf, PathBuf) {
    let stored = registry
        .database
        .read(|connection| load_relocation(connection, &receipt.relocation_id))
        .unwrap();
    let proof = stored.native.copy_proof.as_ref().unwrap();
    let old = Path::new(&stored.receipt.old_path);
    let new = Path::new(&stored.receipt.new_path);
    (
        evidence_path(old, proof).unwrap().join("original"),
        custody_path(parent(new).unwrap(), &proof.id, "target").join("verified"),
    )
}

pub(crate) fn unlinks(registry: &Registry, receipt: &api::Receipt, count: usize) {
    assert!(count > 0);
    let (source, _) = paths(registry, receipt);
    faults().lock().unwrap().1.insert(source, count);
}
