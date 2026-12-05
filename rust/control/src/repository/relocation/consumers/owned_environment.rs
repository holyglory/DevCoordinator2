//! Preserve literal environment values pointing at the complete, registered source root.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize)]
pub(super) struct OwnedEnvironment {
    root: String,
    physical_identity: String,
    declarations: BTreeMap<String, BTreeMap<String, BTreeSet<String>>>,
}

fn invalid() -> DatabaseError {
    blocked(
        "the saved owner environment must identify just the exact stopped process source directory",
    )
    .into()
}

impl OwnedEnvironment {
    pub(super) fn new(old: &Path, moved: Option<&Path>) -> Result<Self, DatabaseError> {
        Ok(Self {
            root: path_text(old)?,
            physical_identity: directory_identity(moved.unwrap_or(old))?,
            declarations: BTreeMap::new(),
        })
    }

    pub(super) fn include(
        &mut self,
        name: &str,
        specification: &serde_json::Value,
    ) -> Result<(), DatabaseError> {
        let old = Path::new(&self.root);
        if !value_bound(specification, old) {
            return Ok(());
        }
        let mut clean = specification.clone();
        let components = clean
            .get_mut("components")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or_else(invalid)?;
        let mut declaration = BTreeMap::new();
        for component in components {
            let name = component
                .get("name")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(invalid)?
                .to_owned();
            let Some(env) = component.get("env").and_then(serde_json::Value::as_object) else {
                continue;
            };
            let variables: BTreeSet<_> = env
                .iter()
                .filter(|(_, value)| value.as_str() == Some(&self.root))
                .map(|(key, _)| key.clone())
                .collect();
            if !variables.is_empty() {
                if component.get("type").and_then(serde_json::Value::as_str) != Some("process") {
                    return Err(invalid());
                }
                Self::mask(component, &variables, &self.root);
                declaration.insert(name, variables);
            }
        }
        if declaration.is_empty()
            || value_bound(&clean, old)
            || self.declarations.insert(name.into(), declaration).is_some()
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.declarations.is_empty()
    }

    fn mask(component: &mut serde_json::Value, variables: &BTreeSet<String>, root: &str) {
        if let Some(env) = component
            .get_mut("env")
            .and_then(serde_json::Value::as_object_mut)
        {
            for variable in variables {
                if env.get(variable).and_then(serde_json::Value::as_str) == Some(root) {
                    env.remove(variable);
                }
            }
        }
    }

    pub(super) fn application_bound(
        &self,
        view: &crate::repository_config::DeploymentInputView,
        root: &Path,
        old: &Path,
    ) -> bool {
        let mut application = view.application.clone();
        if let Some(deployments) = application
            .get_mut("deployment")
            .and_then(serde_json::Value::as_object_mut)
        {
            for (deployment, declared) in &self.declarations {
                if let Some(components) = deployments
                    .get_mut(deployment)
                    .and_then(|d| d.get_mut("component"))
                    .and_then(serde_json::Value::as_object_mut)
                {
                    for (name, variables) in declared {
                        if let Some(component) = components.get_mut(name) {
                            Self::mask(component, variables, &self.root);
                        }
                    }
                }
            }
        }
        if inputs::scoped_bound(
            &serde_json::to_vec(&application).expect("serializable configuration"),
            root,
            old,
        ) {
            return true;
        }
        view.specification.components.iter().any(|component| {
            let mut projected = serde_json::to_value(component).expect("serializable component");
            if let Some(variables) = self
                .declarations
                .get(&view.specification.name)
                .and_then(|components| components.get(&component.name))
            {
                Self::mask(&mut projected, variables, &self.root);
            }
            inputs::scoped_bound(
                &serde_json::to_vec(&projected).expect("serializable component"),
                &root.join(&component.cwd),
                old,
            )
        })
    }
}
