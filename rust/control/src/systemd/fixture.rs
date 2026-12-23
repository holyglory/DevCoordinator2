//! Private systemd namespace for one disposable acceptance or relocation world.
//! Production units and the shared ancestors above the random segment are never targets.

use super::{SystemdCli, SystemdControl, property};
use crate::database::Database;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

pub const OWNERSHIP_MARKER: &str = ".devcoordinator2-root-acceptance";
type UnitProperties = Vec<(String, String)>;

// Each dash in a slice name adds one level in the cgroup tree.
fn slice_path(name: &str) -> PathBuf {
    let mut path = PathBuf::from("/");
    for (end, _) in name.match_indices('-') {
        path.push(format!("{}.slice", &name[..end]));
    }
    path.join(name)
}

pub struct FixtureUnits {
    systemd: SystemdCli,
    base: PathBuf,
    marker: File,
    uid: u32,
    private: String,
    instance: String,
}

impl FixtureUnits {
    pub fn new(base: &Path, uid: u32, case: Option<&str>) -> Result<Self, String> {
        Self::reserve(SystemdCli::default(), base, uid, case)
    }

    fn reserve(
        systemd: SystemdCli,
        base: &Path,
        uid: u32,
        case: Option<&str>,
    ) -> Result<Self, String> {
        let path = base.join(OWNERSHIP_MARKER);
        let mut marker = File::create_new(&path).map_err(|e| e.to_string())?;
        marker.write_all(b"schema=1\n").map_err(|e| e.to_string())?;
        // A dash creates another slice parent. Keep the PID and nonce together
        // so no cleanup ever has to claim a PID-only ancestor.
        let suite = if case.is_some() { "" } else { "relocation-" };
        let nonce = getrandom::u64().map_err(|e| e.to_string())? >> 16;
        let private = format!(
            "devcoordinator2-rustint-{suite}{}x{nonce:012x}",
            std::process::id()
        );
        let instance = match case {
            Some(token) if token.len() == 8 && token.bytes().all(|b| b.is_ascii_hexdigit()) => {
                format!("{private}-{token}")
            }
            Some(_) => return Err("invalid acceptance case token".into()),
            None => private.clone(),
        };
        let owner = Self {
            systemd,
            base: base.to_owned(),
            marker,
            uid,
            private,
            instance,
        };
        if !owner.inventory()?.is_empty() {
            return Err("fixture systemd namespace already in use".into());
        }
        Ok(owner)
    }

    pub fn unit_prefix(&self) -> String {
        if self.instance == self.private {
            self.instance.clone()
        } else {
            format!("{}-test", self.instance)
        }
    }

    pub fn check_owner(&self) -> Result<(), String> {
        // Keep the original file open so even another valid marker at the
        // same path cannot acquire the old world's cleanup authority.
        let path = self.base.join(OWNERSHIP_MARKER);
        let pinned = self.marker.metadata().map_err(|e| e.to_string())?;
        let current = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if !current.is_file()
            || (current.dev(), current.ino()) != (pinned.dev(), pinned.ino())
            || !fs::read(path).is_ok_and(|bytes| bytes == b"schema=1\n")
        {
            return Err("fixture ownership marker changed".into());
        }
        Ok(())
    }

    fn inventory(&self) -> Result<Vec<String>, String> {
        self.systemd
            .list_matching_units(&format!("{}*", self.private))
            .map_err(|e| e.to_string())
    }

    fn inspect(&self, name: &str, extra: &[&str]) -> Result<Option<UnitProperties>, String> {
        // A stop can propagate to another unit even if this cgroup is empty.
        const LINKS: &[&str] = &[
            "RequiredBy",
            "BoundBy",
            "ConsistsOf",
            "RequisiteOf",
            "PropagatesStopTo",
        ];
        let common: &[&str] = &[
            "Id",
            "LoadState",
            "ActiveState",
            "Transient",
            "FragmentPath",
            "DropInPaths",
            "ControlGroup",
            "TasksCurrent",
        ];
        let values = self
            .systemd
            .show_unit(name, &[common, LINKS, extra].concat())
            .map_err(|e| e.to_string())?;
        let get = |key| property(&values, key);
        // systemd may collect an inactive unit between list and show. An empty
        // show response alone can also mean failure, so confirm disappearance.
        if get("ActiveState") == Some("inactive")
            || (get("LoadState") != Some("loaded")
                && !self.inventory()?.iter().any(|unit| unit == name))
        {
            return Ok(None);
        }
        if get("Id") != Some(name)
            || get("LoadState") != Some("loaded")
            || get("DropInPaths") != Some("")
            || LINKS.iter().any(|key| get(key) != Some(""))
        {
            return Err(format!(
                "fixture unit identity or dependencies are unsafe: {name}"
            ));
        }
        Ok(Some(values))
    }

    pub fn cleanup(&self, database: &Database) -> Result<(), String> {
        self.check_owner()?;
        let units = self.inventory()?;
        if units.is_empty() {
            return Ok(());
        }
        // A successful deployment.remove deletes the live rows, but leaves
        // its exact deployment event in this world's private authority.
        let deployments = database
            .read(|db| {
                let mut query = db.prepare(
                    "SELECT d.deployment_id, c.binding_identity FROM deployments d
                 LEFT JOIN components c ON c.deployment_id=d.deployment_id AND c.binding_kind='unit'
                 UNION SELECT deployment_id, NULL FROM owned_events
                 WHERE category='deployment' AND deployment_id IS NOT NULL",
                )?;
                let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
                Ok(rows.collect::<crate::database::Result<Vec<_>>>()?)
            })
            .map_err(|e| e.to_string())?;
        self.retire(units, &deployments)
    }

    fn retire(
        &self,
        units: Vec<String>,
        deployments: &[(String, Option<String>)],
    ) -> Result<(), String> {
        let deploy = format!("{}-deploy", self.instance);
        let mut slices = BTreeSet::from([
            format!("{}.slice", self.private),
            format!("{}.slice", self.instance),
            format!("{deploy}.slice"),
        ]);
        for (id, _) in deployments {
            if id.len() == 17 && id.starts_with('d') && id.bytes().all(|b| b.is_ascii_hexdigit()) {
                slices.insert(format!("{deploy}-{id}.slice"));
            }
        }
        for unit in units.iter().filter(|name| name.ends_with(".service")) {
            let bound = deployments.iter().any(|(id, binding)| {
                binding.as_ref() == Some(unit) && unit.starts_with(&format!("{deploy}-{id}-"))
            });
            self.retire_service(unit, &slices, bound)?;
        }
        // Failed processes pin otherwise inactive slices. Let systemd collect
        // them before observing the remaining hierarchy, deepest first.
        let mut remaining = self.await_retirement(|name| name.ends_with(".service"))?;
        remaining.sort_by_key(|name| std::cmp::Reverse(name.len()));
        for name in remaining {
            if !slices.contains(&name) {
                return Err(format!("unrecognized private fixture unit: {name}"));
            }
            self.retire_slice(&name)?;
        }
        self.await_retirement(|_| true).map(|_| ())
    }

    fn await_retirement(&self, pending: impl Fn(&str) -> bool) -> Result<Vec<String>, String> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let names = self.inventory()?;
            if !names.iter().any(|name| pending(name)) {
                return Ok(names);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "fixture units survived cleanup: {}",
                    names.join(", ")
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn retire_service(
        &self,
        unit: &str,
        slices: &BTreeSet<String>,
        bound: bool,
    ) -> Result<(), String> {
        static PROCESS: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"^(d[0-9a-f]{16})-([a-zA-Z0-9_.-]+)-g[1-9][0-9]*\.service$").unwrap()
        });
        static TEST: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"^w[0-9a-f]{16}-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{6}\.service$").unwrap()
        });
        let refuse = || format!("unverified fixture service: {unit}");
        let (slice, can_stop) =
            if let Some(tail) = unit.strip_prefix(&format!("{}-deploy-", self.instance)) {
                let parts = PROCESS.captures(tail).ok_or_else(refuse)?;
                let slice = format!("{}-deploy-{}.slice", self.instance, &parts[1]);
                if !slices.contains(&slice) {
                    return Err(refuse());
                }
                (
                    slice,
                    self.instance != self.private && bound && &parts[2] != "build",
                )
            } else if unit
                .strip_prefix(&format!("{}-", self.unit_prefix()))
                .is_some_and(|tail| TEST.is_match(tail))
            {
                if self.instance == self.private {
                    (format!("{}.slice", self.private), false)
                } else {
                    ("devcoordinator2-tests.slice".into(), true)
                }
            } else {
                return Err(refuse());
            };
        self.retire_known_service(unit, &slice, can_stop)
    }

    fn retire_known_service(&self, unit: &str, slice: &str, can_stop: bool) -> Result<(), String> {
        let refuse = || format!("unverified fixture service: {unit}");
        let Some(values) = self.inspect(
            unit,
            &["User", "Slice", "WorkingDirectory", "MainPID", "ControlPID"],
        )?
        else {
            return Ok(());
        };
        let get = |key| property(&values, key);
        if get("Transient") != Some("yes")
            || get("FragmentPath") != Some(format!("/run/systemd/transient/{unit}").as_str())
            || get("User") != Some(self.uid.to_string().as_str())
            || get("Slice") != Some(slice)
            || !get("WorkingDirectory").is_some_and(|path| {
                let path = Path::new(path);
                path.starts_with(&self.base)
                    && !path.components().any(|c| c == Component::ParentDir)
            })
        {
            return Err(refuse());
        }
        self.check_owner()?;
        match get("ActiveState") {
            Some("failed")
                if get("MainPID") == Some("0")
                    && get("ControlPID") == Some("0")
                    && get("ControlGroup") == Some("")
                    && matches!(get("TasksCurrent"), Some("0" | "[not set]")) =>
            {
                self.systemd.reset_failed(unit).map_err(|e| e.to_string())
            }
            // Root acceptance deliberately leaves some of its own running
            // processes to teardown. A failed finite build is never one.
            Some("active")
                if can_stop
                    && get("MainPID")
                        .and_then(|v| v.parse::<u32>().ok())
                        .is_some_and(|pid| pid > 1)
                    && get("ControlGroup") == slice_path(slice).join(unit).to_str() =>
            {
                self.systemd.stop_unit(unit).map_err(|e| e.to_string())
            }
            _ => Err(refuse()),
        }
    }

    fn retire_slice(&self, name: &str) -> Result<(), String> {
        let Some(values) = self.inspect(name, &[])? else {
            return Ok(());
        };
        let get = |key| property(&values, key);
        let group = slice_path(name);
        if get("ActiveState") != Some("active")
            || get("Transient") != Some("no")
            || get("FragmentPath") != Some("")
            || get("TasksCurrent") != Some("0")
            || get("ControlGroup") != group.to_str()
        {
            return Err(format!("fixture slice is not private and empty: {name}"));
        }
        let path = self
            .systemd
            .cgroup_root
            .join(group.strip_prefix("/").unwrap());
        if !path.join("cgroup.events").is_file()
            || !self.systemd.prove_cgroup_empty(Some(&path), Duration::ZERO)
        {
            return Err(format!("fixture cgroup is not empty: {name}"));
        }
        self.check_owner()?;
        self.systemd.stop_unit(name).map_err(|e| e.to_string())
    }
}

// Two relocation scenarios intentionally launch native processes outside
// the normal deployment bindings. Give each successful launch its own guard.
#[cfg(test)]
pub(crate) struct FixtureProcess<'a> {
    owner: &'a FixtureUnits,
    spec: super::PersistentUnitSpec,
}

#[cfg(test)]
impl FixtureUnits {
    pub(crate) fn start_process(&self, spec: super::PersistentUnitSpec) -> FixtureProcess<'_> {
        self.check_owner().unwrap();
        assert!(spec.unit.starts_with(&format!("{}-", self.private)));
        assert_eq!(spec.slice_name, format!("{}.slice", self.private));
        assert_eq!(spec.uid, self.uid);
        assert!(spec.working_directory.starts_with(&self.base));
        assert!(!self.inventory().unwrap().contains(&spec.unit));
        self.systemd.start_persistent(&spec).unwrap();
        FixtureProcess { owner: self, spec }
    }

    pub(crate) fn finish_relocation(&self, database: &Database, temp: &mut tempfile::TempDir) {
        let result = self.cleanup(database);
        if result.is_err() || std::thread::panicking() {
            temp.disable_cleanup(true);
        }
        report_cleanup(result);
    }
}

#[cfg(test)]
impl Drop for FixtureProcess<'_> {
    fn drop(&mut self) {
        report_cleanup(self.owner.retire_known_service(
            &self.spec.unit,
            &self.spec.slice_name,
            true,
        ));
    }
}

#[cfg(test)]
fn report_cleanup(result: Result<(), String>) {
    if let Err(error) = result {
        if std::thread::panicking() {
            eprintln!("additional fixture cleanup failure: {error}");
        } else {
            panic!("fixture cleanup failed: {error}");
        }
    }
}

#[cfg(test)]
mod tests;
