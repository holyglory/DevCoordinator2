//! Read-only proof for a stopped process component which never bound a runtime.
//! Diagnostic generation rows remain history; they are not activation pointers.
use super::*;
use crate::systemd::SystemdControl;

pub(super) fn prove(
    context: Option<&DeploymentInputContext>,
    deployment: &str,
    component: &str,
    uid: u32,
) -> Result<String, DatabaseError> {
    let prefix = context
        .and_then(|context| context.unit_prefix.as_deref())
        .filter(|prefix| {
            !prefix.is_empty()
                && prefix.len() <= 200
                && prefix
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        })
        .ok_or_else(|| {
            DatabaseError::Domain(blocked(
                "unbound process relocation requires its verified deployment configuration",
            ))
        })?;
    if uid == 0 {
        return Err(
            blocked("unbound process relocation requires its recorded non-root owner").into(),
        );
    }
    let systemd = crate::systemd::SystemdCli::default();
    // A different/old instance prefix with the same recorded component is
    // uncertainty, never authority to ignore or stop that unit.
    let units = systemd
        .list_matching_units(&format!("*-{deployment}-{component}-g*.service"))
        .map_err(|_| {
            DatabaseError::Domain(blocked(
                "complete unbound process unit inventory is unavailable",
            ))
        })?;
    let slice = format!("{prefix}-{deployment}.slice");
    let slices = systemd
        .list_matching_units(&format!("*-{deployment}.slice"))
        .map_err(|_| {
            DatabaseError::Domain(blocked(
                "complete unbound process slice inventory is unavailable",
            ))
        })?;
    if !units.is_empty() || slices.iter().any(|candidate| candidate != &slice) {
        return Err(
            blocked("unbound process has a native unit or unknown runtime ownership").into(),
        );
    }
    let properties: std::collections::BTreeMap<_, _> = systemd
        .show_unit(&slice, &["Id", "LoadState", "ActiveState", "ControlGroup"])
        .map_err(|_| {
            DatabaseError::Domain(blocked("unbound process slice identity is unavailable"))
        })?
        .into_iter()
        .collect();
    if properties.get("Id") != Some(&slice)
        || !matches!(
            properties.get("LoadState").map(String::as_str),
            Some("loaded" | "not-found")
        )
    {
        return Err(blocked("unbound process slice identity cannot be proven").into());
    }
    let cgroup = systemd
        .control_group_path(&slice)
        .map_err(|_| DatabaseError::Domain(blocked("unbound process cgroup is unavailable")))?;
    if !systemd.prove_cgroup_empty(cgroup.as_deref(), std::time::Duration::ZERO) {
        return Err(blocked("unbound process still has native descendants").into());
    }
    // Empty slices can legitimately be collected between observations. Pin the
    // configured identity and proven absence, not transient unloaded metadata.
    Ok(digest(
        &serde_json::json!({"version":1,"kind":"unbound-process-absence","deployment":deployment,"component":component,"owner":uid,"prefix":prefix,"slice":slice,"native_absent":true}),
    ))
}
