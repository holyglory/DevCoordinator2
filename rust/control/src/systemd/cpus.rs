//! Per-test CPU limits. Only systemd writes the cgroup. The kernel's
//! effective masks, including inherited restrictions, are the final check.

use super::{
    SystemdCli, SystemdError, is_test_suffix, prove_cgroup_empty, run_bounded, slice_path,
    validate_atom,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CORES: usize = 4;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
type Mask = BTreeSet<u16>;

#[derive(Debug, Clone)]
pub(super) struct TestUnits {
    pub prefix: String,
    pub slice: String,
    writes: Arc<Mutex<Writes>>,
}

impl TestUnits {
    pub fn new(prefix: &str, slice: &str) -> Self {
        Self {
            prefix: prefix.into(),
            slice: slice.into(),
            writes: Arc::default(),
        }
    }
}

// One registration, never a global unit cache. Keep both sides of an
// uncertain transition until manager and kernel have confirmed the write.
#[derive(Debug, Default)]
struct Writes {
    identity: Option<(String, String)>,
    assigned: Option<Mask>,
    restored: Option<Mask>,
}

struct TestUnit {
    path: PathBuf,
    invocation: String,
    allowed: Mask,
}

fn error(message: &str) -> SystemdError {
    SystemdError::Operation(message.into())
}

// sysfs and systemd present sorted ranges. Reject overlaps and limit the
// expansion even if a persisted mask is malformed.
fn parse(value: &str) -> Result<Mask, SystemdError> {
    let bad = || SystemdError::Invalid("invalid test CPU list".into());
    let index = |s: &str| {
        if !s.bytes().all(|c| c.is_ascii_digit()) {
            return Err(bad());
        }
        s.parse::<u16>().map_err(|_| bad())
    };
    let mut cpus = Mask::new();
    if !value.is_empty() {
        for range in value.split([',', ' ']) {
            let (start, end) = range.split_once('-').unwrap_or((range, range));
            let (start, end) = (index(start)?, index(end)?);
            if start > end || cpus.last().is_some_and(|last| *last >= start) {
                return Err(bad());
            }
            cpus.extend(start..=end);
        }
    }
    Ok(cpus)
}

fn ranges(cpus: &Mask) -> String {
    let mut values = cpus.iter().copied().peekable();
    let mut parts = Vec::new();
    while let Some(first) = values.next() {
        let mut last = first;
        while let Some(next) = values.next_if(|next| last.checked_add(1) == Some(*next)) {
            last = next;
        }
        parts.push(if first == last {
            first.to_string()
        } else {
            format!("{first}-{last}")
        });
    }
    parts.join(",")
}

fn mask_file(path: &Path) -> Result<Option<Mask>, SystemdError> {
    match fs::read_to_string(path) {
        Ok(value) => parse(value.trim()).map(Some),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(error("cannot read CPU list")),
    }
}

// systemd may enable the cpuset controller only after the first request.
// In that case the nearest enabled ancestor still reports the real limit.
fn inherited(root: &Path, group: &Path) -> Result<Mask, SystemdError> {
    for parent in group
        .ancestors()
        .skip(1)
        .take_while(|p| p.starts_with(root))
    {
        if let Some(value) = mask_file(&parent.join("cpuset.cpus.effective"))? {
            if !value.is_empty() {
                return Ok(value);
            }
            break;
        }
    }
    Err(error("test slice CPU availability is unknown"))
}

pub(super) fn partition(
    cli: &SystemdCli,
    unit: &str,
    cpu_root: &Path,
) -> Result<(String, String), SystemdError> {
    let state = inspect(cli, unit)?.ok_or_else(|| error("timed test service is gone"))?;
    let parent = inherited(&cli.cgroup_root, &state.path)?;
    let online =
        mask_file(&cpu_root.join("online"))?.ok_or_else(|| error("online CPUs unavailable"))?;
    let available = &online & &parent;
    let mut topology = BTreeMap::new();
    for &cpu in &available {
        let base = cpu_root.join(format!("cpu{cpu}/topology"));
        let socket = fs::read_to_string(base.join("physical_package_id"))
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .ok_or_else(|| error("CPU socket information unavailable"))?;
        let siblings = mask_file(&base.join("thread_siblings_list"))?
            .ok_or_else(|| error("CPU thread information unavailable"))?;
        topology.insert(cpu, (socket, siblings));
    }
    let mut whole = Vec::new();
    let mut sockets = BTreeMap::<u32, Vec<_>>::new();
    for (&cpu, core @ (socket, siblings)) in topology.iter().rev() {
        if !siblings.contains(&cpu)
            || siblings
                .intersection(&available)
                .any(|s| topology.get(s) != Some(core))
        {
            return Err(error("inconsistent CPU thread topology"));
        }
        // Select a physical core only once, and only if all of its threads
        // are available. Partial cores remain in the ordinary pool.
        if siblings.first() == Some(&cpu) && siblings.is_subset(&available) {
            whole.push(siblings);
            sockets.entry(*socket).or_default().push(siblings);
        }
    }
    if whole.len() <= CORES {
        return Err(error(
            "need four full timed cores and a remaining ordinary core",
        ));
    }
    // Prefer a single socket, choosing high numbered cores to leave the
    // boot CPU and its siblings to ordinary work whenever possible.
    let pool = sockets
        .values()
        .filter(|v| v.len() >= CORES)
        .max_by_key(|v| v[CORES - 1].first())
        .unwrap_or(&whole);
    let timed: Mask = pool
        .iter()
        .take(CORES)
        .flat_map(|s| s.iter().copied())
        .collect();
    Ok((ranges(&timed), ranges(&(&available - &timed))))
}

// Bind the request to this installation's exact test name and slice, as
// well as the transient service that systemd actually resolved. A failed
// manager query must never be treated as proof the service has exited.
fn inspect(cli: &SystemdCli, unit: &str) -> Result<Option<TestUnit>, SystemdError> {
    let invalid = || SystemdError::Invalid("not a managed transient test service".into());
    let scope = cli.test_units.as_ref().ok_or_else(invalid)?;
    validate_atom("unit", unit)?;
    validate_atom("slice", &scope.slice)?;
    let safe = |name: &str| {
        name.as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    };
    if !safe(&scope.prefix)
        || !safe(&scope.slice)
        || !scope.slice.ends_with(".slice")
        || !unit
            .strip_prefix(&scope.prefix)
            .and_then(|s| s.strip_prefix('-'))
            .is_some_and(is_test_suffix)
    {
        return Err(invalid());
    }
    let group = slice_path(&scope.slice).join(unit);
    let path = cli
        .cgroup_root
        .join(group.strip_prefix("/").map_err(|_| invalid())?);
    let output = run_bounded(
        &cli.systemctl,
        &[
            "show".into(),
            unit.into(),
            "--all".into(),
            "--no-pager".into(),
            "-p".into(),
            "Id,LoadState,ActiveState,Transient,Slice,ControlGroup,InvocationID,AllowedCPUs".into(),
        ],
        COMMAND_TIMEOUT,
    )?;
    let unavailable = || error("cannot confirm test service CPU settings");
    let text = std::str::from_utf8(&output.stdout).map_err(|_| unavailable())?;
    let values: BTreeMap<_, _> = text.lines().filter_map(|s| s.split_once('=')).collect();
    let get = |key| values.get(key).copied().ok_or_else(unavailable);
    if get("Id")? != unit {
        return Err(invalid());
    }
    if get("LoadState")? == "not-found"
        && (output.status.success() || output.status.code() == Some(4))
        && prove_cgroup_empty(&path, Duration::ZERO)
    {
        return Ok(None);
    }
    if !output.status.success() || get("LoadState")? != "loaded" {
        return Err(unavailable());
    }
    if get("Transient")? != "yes" || get("Slice")? != scope.slice {
        return Err(invalid());
    }
    if matches!(get("ActiveState")?, "inactive" | "failed")
        && prove_cgroup_empty(&path, Duration::ZERO)
    {
        return Ok(None);
    }
    if get("ControlGroup")? != group.to_str().ok_or_else(invalid)? {
        return Err(invalid());
    }
    let invocation = get("InvocationID")?;
    if invocation.is_empty() || !path.is_dir() {
        return Err(unavailable());
    }
    Ok(Some(TestUnit {
        path,
        invocation: invocation.to_owned(),
        allowed: parse(get("AllowedCPUs")?)?,
    }))
}

fn verified(
    cli: &SystemdCli,
    path: &Path,
    target: &Mask,
    release: bool,
) -> Result<bool, SystemdError> {
    let raw = mask_file(&path.join("cpuset.cpus"))?;
    let effective = mask_file(&path.join("cpuset.cpus.effective"))?;
    if release {
        let parent = inherited(&cli.cgroup_root, path)?;
        if target.is_empty() {
            // No write reached this service. The controller may not yet be enabled.
            return Ok(match (raw, effective) {
                (None, None) => path.is_dir(),
                (Some(current), Some(actual)) => current.is_empty() && actual == parent,
                _ => false,
            });
        }
        if *target != parent {
            return Ok(false);
        }
    }
    Ok(raw.as_ref() == Some(target) && effective.as_ref() == Some(target))
}

pub(super) fn set(
    cli: &SystemdCli,
    unit: &str,
    requested: &str,
    expected: &str,
) -> Result<bool, SystemdError> {
    let mut requested = parse(requested)?;
    let expected = parse(expected)?;
    let release = requested.is_empty();
    let conflict = || SystemdError::Invalid("test CPU settings changed independently".into());
    let scope = cli.test_units.as_ref().ok_or_else(conflict)?;
    let mut writes = scope
        .writes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(before) = inspect(cli, unit)? else {
        return Ok(false);
    };
    let raw = mask_file(&before.path.join("cpuset.cpus"))?.unwrap_or_default();
    let ours = |mask: &Mask| {
        mask.is_empty()
            || writes.assigned.as_ref() == Some(mask)
            || writes.restored.as_ref() == Some(mask)
    };
    if writes
        .identity
        .as_ref()
        .is_some_and(|(name, id)| name != unit || *id != before.invocation)
        || !ours(&before.allowed)
        || !ours(&raw)
    {
        return Err(conflict());
    }
    let parent = inherited(&cli.cgroup_root, &before.path)?;
    if release {
        if writes
            .assigned
            .as_ref()
            .is_some_and(|mask| *mask != expected)
        {
            return Err(conflict());
        }
        if !before.allowed.is_empty() || !raw.is_empty() {
            // Linux can reject an empty cpuset on a populated service even
            // when systemd accepted the request. Restore all parent CPUs.
            requested = parent;
        }
    } else {
        let initial = expected.is_empty()
            && writes.assigned.is_none()
            && ((before.allowed.is_empty() && raw.is_empty())
                || (writes.restored.as_ref() == Some(&parent)
                    && before.allowed == parent
                    && verified(cli, &before.path, &parent, true)?));
        let assigned = writes.assigned.as_ref() == Some(&before.allowed)
            && (before.allowed == expected || before.allowed == requested)
            && raw == before.allowed;
        if !initial && !assigned {
            return Err(conflict());
        }
        if !requested.is_subset(&parent) {
            return Err(SystemdError::Invalid(
                "requested test CPUs are unavailable".into(),
            ));
        }
    }
    if before.allowed != requested || raw != requested {
        writes.identity = Some((unit.to_owned(), before.invocation.clone()));
        if release {
            writes.restored = Some(requested.clone());
        } else {
            writes.assigned = Some(requested.clone());
        }
        let output = run_bounded(
            &cli.systemctl,
            &[
                "set-property".into(),
                "--runtime".into(),
                unit.into(),
                format!("AllowedCPUs={}", ranges(&requested)).into(),
            ],
            COMMAND_TIMEOUT,
        )?;
        let Some(after) = inspect(cli, unit).map_err(|_| error("test CPU readback failed"))? else {
            return Ok(false);
        };
        if !output.status.success()
            || before.invocation != after.invocation
            || after.allowed != requested
        {
            return Err(error("systemd did not confirm the requested test CPUs"));
        }
    }

    // systemd may realize the controller asynchronously. Never accept its
    // configured value alone, even for an idempotent call or a release.
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        if verified(cli, &before.path, &requested, release)
            .map_err(|_| error("test CPU verification failed"))?
        {
            if release {
                writes.assigned = None;
                if requested.is_empty() {
                    writes.restored = None;
                }
            } else {
                writes.restored = None;
            }
            return Ok(true);
        }
        if !before.path.is_dir() || Instant::now() >= deadline {
            return match inspect(cli, unit) {
                Ok(None) => Ok(false),
                _ => Err(error("kernel did not confirm the requested test CPUs")),
            };
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
