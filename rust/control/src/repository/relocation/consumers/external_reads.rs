//! Preserve exact reads through an existing outward-pointing directory symlink
//! while an unrelated stopped deployment keeps its saved environment unchanged.
use super::*;
use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;

#[derive(Default, Serialize)]
pub(super) struct Reads {
    directories: BTreeMap<String, (PathBuf, u64, u64, u32, u32, u32)>,
    variables: BTreeMap<String, BTreeMap<String, String>>,
}

fn invalid() -> DatabaseError {
    blocked("the saved environment path is not a verified external directory read").into()
}

impl Reads {
    pub(super) fn capture(
        spec: &serde_json::Value,
        old: &Path,
        moved: Option<&Path>,
    ) -> Result<Self, DatabaseError> {
        let mut clean = spec.clone();
        let mut reads = Self::default();
        for component in clean
            .get_mut("components")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or_else(invalid)?
        {
            let name = component
                .get("name")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(invalid)?
                .to_owned();
            if let Some(environment) = component
                .get_mut("env")
                .and_then(serde_json::Value::as_object_mut)
            {
                for (variable, value) in environment.iter_mut() {
                    let Some(raw) = value.as_str() else { continue };
                    if !text_bound(raw, old) {
                        continue;
                    }
                    let relative = Path::new(raw).strip_prefix(old).map_err(|_| invalid())?;
                    if relative.as_os_str().is_empty()
                        || relative
                            .components()
                            .any(|c| !matches!(c, std::path::Component::Normal(_)))
                        || old.join(relative).as_os_str() != std::ffi::OsStr::new(raw)
                    {
                        return Err(invalid());
                    }
                    let root = moved.unwrap_or(old);
                    let mut cursor = root.to_owned();
                    let mut outward = false;
                    for piece in relative.components() {
                        cursor.push(piece);
                        let meta = std::fs::symlink_metadata(&cursor).map_err(|_| invalid())?;
                        if !outward && meta.is_symlink() {
                            let link = std::fs::read_link(&cursor).map_err(|_| invalid())?;
                            if !link.is_absolute()
                                || link.canonicalize().ok().as_deref() != Some(&link)
                                || link.starts_with(root)
                                || link.starts_with(old)
                            {
                                return Err(invalid());
                            }
                            outward = true;
                        } else if meta.is_symlink() || !meta.is_dir() {
                            return Err(invalid());
                        }
                    }
                    if !outward {
                        return Err(invalid());
                    }
                    let target = cursor.canonicalize().map_err(|_| invalid())?;
                    let meta = std::fs::symlink_metadata(&target).map_err(|_| invalid())?;
                    if !meta.is_dir() || target.starts_with(old) || target.starts_with(root) {
                        return Err(invalid());
                    }
                    reads
                        .variables
                        .entry(name.clone())
                        .or_default()
                        .insert(variable.to_owned(), raw.to_owned());
                    reads.directories.insert(
                        raw.to_owned(),
                        (
                            target.clone(),
                            meta.dev(),
                            meta.ino(),
                            meta.mode(),
                            meta.uid(),
                            meta.gid(),
                        ),
                    );
                    *value = serde_json::Value::String(target.to_string_lossy().into_owned());
                }
            }
        }
        if reads.directories.is_empty() || value_bound(&clean, old) {
            return Err(invalid());
        }
        Ok(reads)
    }

    pub(super) fn saved_environment_matches(&self, name: &str, bytes: &[u8], old: &Path) -> bool {
        let Some(expected) = self.variables.get(name) else {
            return !text_bound(&String::from_utf8_lossy(bytes), old);
        };
        let Some(mut actual) = crate::deployment_files::decode_saved_process_environment(bytes)
        else {
            return false;
        };
        // Remove only this component's exact verified external directory reads.
        for (variable, directory) in expected {
            if actual.remove(variable).as_ref() != Some(directory) {
                return false;
            }
        }
        !actual.values().any(|value| text_bound(value, old))
    }

    fn project_environment(&self, name: &str, component: &mut serde_json::Value) {
        let Some(expected) = self.variables.get(name) else {
            return;
        };
        let Some(environment) = component
            .get_mut("env")
            .and_then(serde_json::Value::as_object_mut)
        else {
            return;
        };
        for (variable, value) in environment {
            if let Some(original) = expected.get(variable)
                && value.as_str() == Some(original)
                && let Some(target) = self.directories.get(original)
            {
                *value = serde_json::Value::String(target.0.to_string_lossy().into_owned());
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
            for deployment in deployments.values_mut() {
                if let Some(components) = deployment
                    .get_mut("component")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    for (name, component) in components {
                        self.project_environment(name, component);
                    }
                }
            }
        }
        if inputs::scoped_bound(&serde_json::to_vec(&application).unwrap(), root, old) {
            return true;
        }
        view.specification.components.iter().any(|c| {
            let mut value = serde_json::to_value(c).unwrap();
            self.project_environment(&c.name, &mut value);
            inputs::scoped_bound(
                &serde_json::to_vec(&value).unwrap(),
                &root.join(&c.cwd),
                old,
            )
        })
    }
}
