//! Read the exact pre-Compose-lifecycle process record without rewriting it.
//! The original fields/defaults are preserved in e856155^:deploy_config.py;
//! e856155 added only neutral Compose options for non-Compose components.
use super::*;

const HISTORICAL_KEYS: &[&str] = &[
    "name",
    "type",
    "order",
    "independent_control",
    "depends_on",
    "env",
    "command",
    "cwd",
    "wants_port",
    "route",
    "health",
    "persistent_paths",
    "image",
    "container_port",
    "volumes",
    "compose_file",
    "services",
    "database",
    "user",
    "shared_from",
    "tcp",
];

pub(super) fn decode(value: &JsonValue) -> Result<ComponentSpec, RepositoryConfigError> {
    if value.get("compose_file").is_none() {
        return serde_json::from_value(value.clone()).map_err(|_| {
            RepositoryConfigError::new("saved component specification is unavailable")
        });
    }
    let object = value.as_object().ok_or_else(|| {
        RepositoryConfigError::new("saved process specification is not an object")
    })?;
    if object.len() != HISTORICAL_KEYS.len()
        || HISTORICAL_KEYS.iter().any(|key| !object.contains_key(*key))
        || object.get("type").and_then(JsonValue::as_str) != Some("process")
        || [
            "compose_file",
            "image",
            "container_port",
            "database",
            "user",
            "shared_from",
            "tcp",
        ]
        .iter()
        .any(|key| !object[*key].is_null())
        || ["services", "volumes"]
            .iter()
            .any(|key| !object[*key].as_array().is_some_and(Vec::is_empty))
    {
        return Err(RepositoryConfigError::new(
            "saved legacy process specification is ambiguous or contains non-process options",
        ));
    }
    if let Some(health) = object["health"].as_object()
        && (health.len() != 3
            || ["kind", "path", "timeout_seconds"]
                .iter()
                .any(|key| !health.contains_key(*key)))
    {
        return Err(RepositoryConfigError::new(
            "saved legacy process health specification is ambiguous",
        ));
    }
    let mut normalized = value.clone();
    let target = normalized.as_object_mut().unwrap();
    target.remove("compose_file");
    target.insert("compose_files".into(), serde_json::json!([]));
    target.insert("compose_env_file".into(), JsonValue::Null);
    target.insert("compose_build".into(), JsonValue::Bool(false));
    target.insert("finite_services".into(), serde_json::json!([]));
    target.insert("independent_services".into(), serde_json::json!([]));
    target.insert(
        "compose_timeout_seconds".into(),
        COMPOSE_READINESS_TIMEOUT_DEFAULT.into(),
    );
    serde_json::from_value(normalized).map_err(|_| {
        RepositoryConfigError::new("saved legacy process specification has invalid fields")
    })
}
