//! Preserve declared services already missing from the stopped project. No
//! absent service is created. Its normal managed model retains the original
//! named volumes and networks if a later deployment explicitly restores it.
use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn preserve_services(
    owner: &Deployments,
    consumer: &crate::repository::relocation::consumers::RelocationConsumer,
    saved: &RelocationComponent,
    context: &ComposeContext,
    base: &Value,
    present: &BTreeSet<String>,
    allowed: &BTreeSet<String>,
    volumes: &mut BTreeMap<String, Value>,
    networks: &BTreeMap<String, Value>,
    payloads: &mut BTreeMap<(PathBuf, bool), String>,
) -> Result<BTreeMap<String, Value>, ProtocolError> {
    let specs = base["services"]
        .as_object()
        .ok_or_else(|| failed("resolved Compose services are missing"))?;
    let selected = consumer.specification["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|v| v["name"].as_str() == Some(saved.name.as_str()))
        .ok_or_else(|| failed("stopped Compose declaration is missing"))?;
    let mut names = selected["services"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<BTreeSet<_>>();
    if names.is_empty() {
        names.extend(specs.keys().map(String::as_str));
    }
    let missing = names
        .into_iter()
        .filter(|name| !present.contains(*name))
        .collect::<Vec<_>>();
    let mut result = BTreeMap::new();
    if missing.is_empty() {
        return Ok(result);
    }
    let desires = owner
        .store
        .compose_service_desires(&consumer.deployment_id, &saved.name)?;
    for name in missing {
        if saved.state != "stopped"
            || saved.desired_state != "stopped"
            || desires.get(name).is_some_and(|state| state != "stopped")
        {
            return Err(failed(
                "an absent Compose service must already be stopped before relocation",
            ));
        }
        let spec = specs
            .get(name)
            .ok_or_else(|| failed("an absent Compose service lacks its original declaration"))?;
        let mut service = json!({});
        if let Some(value) = spec.get("container_name") {
            service["container_name"] = value.clone();
        }
        if let Some(value) = spec.get("networks") {
            if !value.as_object().is_some_and(|entries| {
                entries.keys().all(|key| {
                    networks
                        .values()
                        .any(|network| network["key"].as_str() == Some(key))
                })
            }) {
                return Err(failed("an absent service references an unverified network"));
            }
            service["networks"] = value.clone();
        }
        let mut mounts = Vec::new();
        for mount in spec["volumes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| v["type"] == "volume")
        {
            let key = text(mount, "source")?;
            let physical = text(&base["volumes"][key], "name")?;
            if !volumes.contains_key(physical) {
                let v = inspect(
                    owner.docker.as_ref(),
                    vec!["volume".into(), "inspect".into(), physical.into()],
                )?;
                if text(&v, "Name")? != physical
                    || v["Driver"] != "local"
                    || v["Options"].as_object().is_some_and(|o| !o.is_empty())
                    || v["Labels"]["com.docker.compose.project"] != context.project
                    || v["Labels"]["com.docker.compose.volume"] != key
                {
                    return Err(failed(
                        "an absent service requires its original locally owned named volume",
                    ));
                }
                resource_consumers(owner.docker.as_ref(), physical, allowed)?;
                let path = PathBuf::from(text(&v, "Mountpoint")?);
                let fingerprint = preserved_volume_fingerprint(&path)?;
                payloads.insert((path, true), fingerprint);
                volumes.insert(physical.into(),json!({"key":key,"name":physical,"identity":resource_identity(&v,false),"implicit":false,"service":name,"target":text(mount,"target")?}));
            } else if volumes[physical]["key"] != key {
                return Err(failed("absent service volume ownership differs"));
            }
            let mut retained = mount.clone();
            retained["source"] = json!(preserved_key(physical));
            mounts.push(retained);
        }
        if !mounts.is_empty() {
            service["volumes"] = json!(mounts);
        }
        result.insert(name.to_owned(), service);
    }
    Ok(result)
}
