//! Exact-fixture fault injection. This module is absent from product builds.
use super::*;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

#[cfg(target_os = "linux")]
struct AliasChange {
    target: PathBuf,
    action: Box<dyn FnOnce()>,
}

#[cfg(target_os = "linux")]
thread_local! {
    static ALIAS_CHANGE: std::cell::RefCell<Option<AliasChange>> = const { std::cell::RefCell::new(None) };
}

// Only the matching mount in this test thread's private namespace can trigger the change.
#[cfg(target_os = "linux")]
pub(crate) fn on_alias(target: &Path, action: impl FnOnce() + 'static) {
    ALIAS_CHANGE.with(|slot| {
        assert!(slot.borrow().is_none());
        slot.replace(Some(AliasChange {
            target: target.to_owned(),
            action: Box::new(action),
        }));
    });
}

#[cfg(target_os = "linux")]
pub(super) fn alias_observed(target: &Path) {
    let change = ALIAS_CHANGE.with(|slot| slot.borrow_mut().take_if(|item| item.target == target));
    if let Some(change) = change {
        (change.action)();
    }
}

type Faults = (BTreeSet<(String, String)>, BTreeMap<PathBuf, usize>);
fn faults() -> &'static Mutex<Faults> {
    static FAULTS: OnceLock<Mutex<Faults>> = OnceLock::new();
    FAULTS.get_or_init(|| Mutex::new((BTreeSet::new(), BTreeMap::new())))
}

#[derive(Clone, Copy)]
pub(crate) enum PrepareFault {
    Revision,
    Winner,
    Ambiguous,
}
type PrepareFaults = (BTreeMap<PathBuf, PrepareFault>, BTreeSet<PathBuf>);
fn prepare_faults() -> &'static Mutex<PrepareFaults> {
    static FAULTS: OnceLock<Mutex<PrepareFaults>> = OnceLock::new();
    FAULTS.get_or_init(|| Mutex::new((BTreeMap::new(), BTreeSet::new())))
}

pub(crate) fn prepare(path: &Path, fault: PrepareFault) {
    prepare_faults()
        .lock()
        .unwrap()
        .0
        .insert(path.to_owned(), fault);
}

pub(crate) fn after_prepare(
    registry: &Registry,
    request: &api::Prepare,
    caller: &Caller,
) -> Result<(), ProtocolError> {
    let action = prepare_faults()
        .lock()
        .unwrap()
        .0
        .remove(Path::new(&request.old_path));
    match action {
        Some(PrepareFault::Revision) => registry.database.transaction(|connection| {connection.execute("UPDATE project_checkouts SET revision=revision+1,record_json=jsonb_set(record_json,'{revision}',to_jsonb(revision+1)) WHERE project_id=$1 AND worktree_id=$2",(&request.project_id,&request.worktree_id))?;Ok(())}).map_err(db_error)?,
        Some(PrepareFault::Winner) => {registry.relocate_prepare(request.clone(),caller)?;},
        Some(PrepareFault::Ambiguous) => {prepare_faults().lock().unwrap().1.insert(PathBuf::from(&request.old_path));},
        None => {},
    }
    Ok(())
}

pub(crate) fn prepare_result(
    request: &api::Prepare,
    result: Result<api::Receipt, ProtocolError>,
) -> Result<api::Receipt, ProtocolError> {
    let lost = prepare_faults()
        .lock()
        .unwrap()
        .1
        .remove(Path::new(&request.old_path));
    if lost && result.is_ok() {
        return Err(fail("injected ambiguous prepare response after commit"));
    }
    result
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

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
pub(crate) fn unlinks(registry: &Registry, receipt: &api::Receipt, count: usize) {
    assert!(count > 0);
    let (source, _) = paths(registry, receipt);
    faults().lock().unwrap().1.insert(source, count);
}
