use serde_json::{Value, json};
use std::collections::BTreeSet;

// Apply only when comparing a stopped replacement. Frozen recipe digests retain
// the exact representation observed on the original container.
pub(super) fn canonicalize(recipe: &mut Value) {
    if let Some(environment) = recipe.pointer_mut("/0/Env").and_then(Value::as_array_mut) {
        let mut names = BTreeSet::new();
        let unique_assignments = environment.iter().all(|entry| {
            entry
                .as_str()
                .and_then(|entry| entry.split_once('='))
                .is_some_and(|(name, _)| !name.is_empty() && names.insert(name))
        });
        if unique_assignments {
            environment.sort_unstable_by(|a, b| a.as_str().cmp(&b.as_str()));
        }
    }

    // Compose serializes its dependency map into a comma-separated label.
    if let Some(label) = recipe.pointer_mut("/0/Labels/com.docker.compose.depends_on")
        && let Some(raw) = label.as_str()
    {
        let mut dependencies = raw.split(',').collect::<Vec<_>>();
        dependencies.sort_unstable();
        *label = json!(dependencies.join(","));
    }

    // Docker may report default DNS as null on create and [] after a run.
    // Preserve missing keys and the order of every explicit DNS list.
    if let Some(host) = recipe.get_mut(1).and_then(Value::as_object_mut) {
        for field in ["Dns", "DnsOptions", "DnsSearch"] {
            if let Some(value) = host.get_mut(field)
                && value.is_null()
            {
                *value = json!([]);
            }
        }
    }
}

// Docker can key a created secondary endpoint by network ID while the stopped
// original uses the network name. Use only its exact frozen resource entry.
pub(super) fn resolve_networks(info: &mut Value, frozen: &Value) -> bool {
    let Some(endpoints) = info
        .pointer_mut("/NetworkSettings/Networks")
        .and_then(Value::as_object_mut)
    else {
        return false;
    };
    let Some(resources) = frozen.as_array() else {
        return false;
    };
    let mut named = serde_json::Map::new();
    for (key, endpoint) in std::mem::take(endpoints) {
        let mut matches = resources.iter().filter(|network| {
            network["name"].as_str() == Some(&key) || network["id"].as_str() == Some(&key)
        });
        let Some(resource) = matches.next() else {
            return false;
        };
        let Some(name) = resource["name"].as_str() else {
            return false;
        };
        if matches.next().is_some()
            || endpoint
                .get("NetworkID")
                .is_some_and(|id| !id.is_null() && id.as_str() != Some("") && id != &resource["id"])
            || named.insert(name.to_owned(), endpoint).is_some()
        {
            return false;
        }
    }
    *endpoints = named;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe(env: Value, host: Value) -> Value {
        let mut recipe = json!([{"Env":env},host,[],{}]);
        canonicalize(&mut recipe);
        recipe
    }

    #[test]
    fn only_unique_assignments_and_explicit_empty_dns_are_interchangeable() {
        let empty = json!({"Dns": [], "DnsOptions": [], "DnsSearch": []});
        let unset = json!({"Dns": null, "DnsOptions": null, "DnsSearch": null});
        let env = json!(["Z=first=second", "A="]);
        let original = recipe(env.clone(), empty.clone());
        assert_eq!(
            original,
            recipe(json!(["A=", "Z=first=second"]), unset.clone())
        );
        for other in [
            json!(["A=", "Z=changed"]),
            json!(["Z=first=second"]),
            json!(["A=", "Z=first=second", "A="]),
        ] {
            assert_ne!(original, recipe(other, unset.clone()));
        }
        for (a, b) in [
            (json!(["A=one", "A=two"]), json!(["A=two", "A=one"])),
            (json!(["Z", "A="]), json!(["A=", "Z"])),
            (json!(["Z=", "=x"]), json!(["=x", "Z="])),
            (json!([false, "Z="]), json!(["Z=", false])),
        ] {
            assert_ne!(recipe(a, empty.clone()), recipe(b, unset.clone()));
        }
        for field in ["Dns", "DnsOptions", "DnsSearch"] {
            let mut explicit = unset.clone();
            explicit[field] = json!(["one", "two"]);
            let mut reversed = explicit.clone();
            reversed[field] = json!(["two", "one"]);
            assert_ne!(original, recipe(env.clone(), explicit.clone()));
            assert_ne!(recipe(env.clone(), explicit), recipe(env.clone(), reversed));
            let mut absent = unset.clone();
            absent.as_object_mut().unwrap().remove(field);
            assert_ne!(original, recipe(env.clone(), absent));
        }
    }

    #[test]
    fn endpoint_resolution_preserves_settings_and_requires_one_exact_frozen_identity() {
        let resources = json!([{"name":"backend","id":"full-backend-id"},{"name":"publish","id":"full-publish-id"}]);
        let endpoint = json!({"NetworkID":"","Aliases":["worker"],"IPAMConfig":null});
        let info = |endpoints: Value| json!({"NetworkSettings":{"Networks":endpoints}});
        let mut actual = info(json!({"backend":{},"full-publish-id":endpoint}));
        assert!(resolve_networks(&mut actual, &resources));
        assert_eq!(actual, info(json!({"backend":{},"publish":endpoint})));
        for endpoints in [
            json!({"full-pub":endpoint}),
            json!({"other":endpoint}),
            json!({"publish":endpoint, "full-publish-id":endpoint}),
            json!({"publish":{"NetworkID":"full-backend-id"}}),
        ] {
            assert!(!resolve_networks(&mut info(endpoints), &resources));
        }
        let ambiguous = json!([{"name":"backend","id":"full-backend-id"},{"name":"full-backend-id","id":"other"}]);
        assert!(!resolve_networks(
            &mut info(json!({"full-backend-id":endpoint})),
            &ambiguous
        ));
    }
}
