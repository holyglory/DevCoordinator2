//! Validate the graph the caller will run. The complete configuration and
//! relocation validators intentionally continue to inspect every declaration.

use super::*;
use devcoordinator2_api::results::TestConfigDiagnostic;
use devcoordinator2_executor_protocol::{CheckPhase, ConsumedArtifact};

const MAX_DIAGNOSTICS: usize = 16;

struct Request<'a> {
    checks: HashSet<&'a str>,
    tier: ValidationTier,
    composed: bool,
}

impl Request<'_> {
    fn includes(&self, test: &str, check: &str) -> bool {
        if self.composed {
            self.checks.contains(format!("{test}/{check}").as_str())
                || self
                    .checks
                    .contains(composed_check_key(test, check).as_str())
        } else {
            self.checks.contains(check)
        }
    }

    fn database_phases(
        &self,
        spec: &mut TestSpec,
        raw: &[Value],
    ) -> Result<(), RepositoryConfigError> {
        if spec
            .postgres
            .as_ref()
            .is_none_or(|postgres| postgres.cases_only)
        {
            return Ok(());
        }
        let scope = if self.composed { &spec.name } else { "default" };
        let (_, setup, cleanup) = crate::test_databases::shared_phase_ids(scope);
        if !self.composed
            && raw.iter().any(|value| {
                value
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| name == setup || name == cleanup)
            })
        {
            return Err(RepositoryConfigError::new(
                "automatic database phase conflicts with a declared check name",
            ));
        }
        if self.checks.contains(setup.as_str()) || self.checks.contains(cleanup.as_str()) {
            let mut minimum = ValidationTier::Release;
            for (index, value) in raw.iter().enumerate() {
                minimum = minimum.min(declared_tier(
                    value,
                    &format!("[test.{}.check[{index}]]", spec.name),
                )?);
            }
            spec.shared_phase_tiers.insert(setup, minimum);
            spec.shared_phase_tiers.insert(cleanup, minimum);
        }
        Ok(())
    }
}

pub(crate) fn load_requested_test_spec(
    root: &Path,
    test_name: Option<&str>,
    targets: &[String],
    requested: &[String],
    cases: &BTreeMap<String, Vec<String>>,
    tier: ValidationTier,
) -> Result<(TestSpec, Vec<TestConfigDiagnostic>), RepositoryConfigError> {
    let parsed = read_config(root)?;
    let sections = test_sections(&parsed)?;
    let ordered = selected_tests(&sections, test_name, targets)?;
    let request = Request {
        checks: requested
            .iter()
            .chain(cases.keys())
            .map(String::as_str)
            .collect(),
        tier,
        composed: !targets.is_empty(),
    };
    let mut selected = BTreeMap::new();
    let mut invalid_graphs = Vec::new();
    let mut diagnostics = Vec::new();
    for (name, value) in sections.named {
        let needed = ordered.iter().any(|target| target == name);
        if !needed && diagnostics.len() > MAX_DIAGNOSTICS {
            continue;
        }
        let (mut spec, raw) = match test_settings(&parsed, name, value) {
            Ok(settings) => settings,
            Err(error) if needed => return Err(error),
            Err(_) => {
                diagnostics.push(TestConfigDiagnostic {
                    field: if test_name_regex().is_match(name) {
                        format!("test.{name}")
                    } else {
                        "test".into()
                    },
                    message: "Invalid settings. Validate the complete repository configuration."
                        .into(),
                });
                continue;
            }
        };
        match spec
            .validate_checks(&parsed.root, raw)
            .and_then(|checks| validate_and_compile_dependencies(name, checks, &HashSet::new()))
        {
            Ok(checks) => spec.checks = checks,
            Err(issue) => {
                if needed {
                    if request.checks.is_empty() && tier == ValidationTier::Release {
                        return Err(issue.error);
                    }
                    invalid_graphs.push((name, raw));
                }
                // Messages from strict validation may contain configuration
                // values. Only publish validated names and fixed explanations.
                diagnostics.push(TestConfigDiagnostic {
                    field: match issue.index {
                        Some(index) => format!("test.{name}.check[{index}]"),
                        None => format!("test.{name}.check"),
                    },
                    message: issue.hint.into(),
                });
            }
        }
        if needed {
            request.database_phases(&mut spec, raw)?;
            selected.insert(name.to_owned(), spec);
        }
    }
    // Fixture-only selections have no repository command or cleanup closure.
    // They still need valid shared settings, reserved identities and tiers.
    let phases_only = !request.checks.is_empty()
        && request.checks.iter().all(|check| {
            selected
                .values()
                .any(|spec| spec.shared_phase_tiers.contains_key(*check))
        });
    if !phases_only {
        for (name, raw) in invalid_graphs {
            let spec = selected.get_mut(name).expect("selected test");
            spec.checks = focused_checks(&parsed.root, spec, raw, &request)?;
        }
    }
    if diagnostics.len() > MAX_DIAGNOSTICS {
        diagnostics.truncate(MAX_DIAGNOSTICS - 1);
        diagnostics.push(TestConfigDiagnostic {
            field: "test".into(),
            message: "More errors omitted. Validate the complete repository configuration.".into(),
        });
    }
    let spec = if request.composed {
        compose_tests(root, ordered, selected)?
    } else {
        selected
            .remove(&ordered[0])
            .expect("selected test was validated")
    };
    Ok((spec, diagnostics))
}

fn selected_tests(
    sections: &TestSections<'_>,
    test_name: Option<&str>,
    targets: &[String],
) -> Result<Vec<String>, RepositoryConfigError> {
    if !targets.is_empty() {
        if targets.len() > 32 {
            return Err(RepositoryConfigError::new(
                "composition requires one to 32 named targets",
            ));
        }
        let mut ordered = targets.to_vec();
        ordered.sort();
        ordered.dedup();
        if ordered.len() != targets.len() {
            return Err(RepositoryConfigError::new("composition repeats a target"));
        }
        for name in &ordered {
            if !sections.named.contains_key(name.as_str()) {
                return Err(RepositoryConfigError::new(format!(
                    "target {name:?} is not declared"
                )));
            }
        }
        return Ok(ordered);
    }
    let selected = match test_name.or(sections.default.as_deref()) {
        Some(name) => name,
        None if sections.named.len() == 1 => sections.named.keys().next().expect("one test"),
        None => {
            return Err(RepositoryConfigError::new(
                "multiple tests defined; set test.default or name one",
            ));
        }
    };
    if !sections.named.contains_key(selected) {
        return Err(RepositoryConfigError::new(format!(
            "test {selected:?} is not defined (available: {:?})",
            sections.named.keys().collect::<Vec<_>>()
        )));
    }
    Ok(vec![selected.to_owned()])
}

// Unlike ordinary dependencies, an invalidator or a cleanup can affect a
// requested check without being named by it. Read these edges before dropping
// a malformed declaration. Ambiguous identities and edges remain errors.
struct Incoming<'a> {
    name: &'a str,
    invalidates: Vec<String>,
    cleanup: Option<Vec<String>>,
}

fn incoming<'a>(
    test: &str,
    index: usize,
    value: &'a Value,
) -> Result<Incoming<'a>, RepositoryConfigError> {
    let label = format!("[test.{test}.check[{index}]]");
    let item = value
        .as_table()
        .ok_or_else(|| RepositoryConfigError::new(format!("{label} must be a table")))?;
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| check_name_regex().is_match(name))
        .ok_or_else(|| RepositoryConfigError::new(format!("{label}.name is invalid")))?;
    let mut invalidates = string_list(
        &format!("{label}.invalidates"),
        item.get("invalidates"),
        false,
    )?;
    if let Some(target) = optional_string(item, "qualification_of", &label)? {
        invalidates.push(target);
    }
    let cleanup = if item.get("phase").and_then(Value::as_str) == Some("cleanup") {
        let mut dependencies = string_list(&format!("{label}.after"), item.get("after"), false)?;
        dependencies.extend(string_list(
            &format!("{label}.requires"),
            item.get("requires"),
            false,
        )?);
        for consumed in
            decode_optional::<Vec<ConsumedArtifact>>(item, "consumes", &label)?.unwrap_or_default()
        {
            dependencies.push(consumed.check);
        }
        Some(dependencies)
    } else {
        None
    };
    Ok(Incoming {
        name,
        invalidates,
        cleanup,
    })
}

fn focused_checks(
    root: &Path,
    spec: &TestSpec,
    raw: &[Value],
    request: &Request<'_>,
) -> Result<Vec<CheckPlan>, RepositoryConfigError> {
    let mut all = HashSet::new();
    let mut required = HashSet::new();
    let mut declarations = Vec::new();
    for (index, value) in raw.iter().enumerate() {
        let entry = incoming(&spec.name, index, value)?;
        if !all.insert(entry.name.to_owned()) {
            return Err(RepositoryConfigError::new(format!(
                "[test.{}] duplicate check {:?}",
                spec.name, entry.name
            )));
        }
        let selected = if request.checks.is_empty() {
            declared_tier(value, &format!("[test.{}.check[{index}]]", spec.name))? <= request.tier
        } else {
            request.includes(&spec.name, entry.name)
        };
        if selected {
            required.insert(entry.name.to_owned());
        }
        declarations.push(entry);
    }
    let mut included = required.clone();
    let mut checks = BTreeMap::<usize, CheckPlan>::new();
    let mut expanded = HashSet::new();
    loop {
        let previous = (included.len(), required.len());
        for (index, entry) in declarations.iter().enumerate() {
            if !required.contains(entry.name)
                && entry
                    .invalidates
                    .iter()
                    .any(|target| included.contains(target))
            {
                required.insert(entry.name.to_owned());
                included.insert(entry.name.to_owned());
            }
            if !included.contains(entry.name)
                && entry.cleanup.as_ref().is_some_and(|dependencies| {
                    dependencies.is_empty()
                        || dependencies.iter().any(|name| included.contains(name))
                })
            {
                included.insert(entry.name.to_owned());
            }
            if !included.contains(entry.name) {
                continue;
            }
            if let std::collections::btree_map::Entry::Vacant(slot) = checks.entry(index) {
                slot.insert(spec.validate_check(root, index, &raw[index])?);
            }
            let check = &checks[&index];
            if required.contains(entry.name)
                && expanded.insert(index)
                && (check.phase != CheckPhase::Cleanup || !request.checks.is_empty())
            {
                for dependency in check.after.iter().chain(&check.requires) {
                    required.insert(dependency.clone());
                    included.insert(dependency.clone());
                }
            }
        }
        if previous == (included.len(), required.len()) {
            break;
        }
    }
    let omitted = all.difference(&included).cloned().collect::<HashSet<_>>();
    // A cleanup can follow several alternative owners. Leave unknown names
    // intact for strict validation, but don't schedule an unrelated owner.
    for check in checks
        .values_mut()
        .filter(|check| check.phase == CheckPhase::Cleanup)
    {
        check.after.retain(|name| !omitted.contains(name));
        check.requires.retain(|name| !omitted.contains(name));
    }
    validate_and_compile_dependencies(&spec.name, checks.into_values().collect(), &omitted)
        .map_err(Into::into)
}
