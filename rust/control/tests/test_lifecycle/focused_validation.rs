use super::*;
use devcoordinator2_api::ProtocolError;
use serde_json::{Value, json};

fn start(world: &LifecycleWorld, mut fields: Value) -> Result<TestStarted, ProtocolError> {
    fields["path"] = json!(world.worktree);
    world
        .lifecycle
        .start(serde_json::from_value(fields).unwrap(), &world.caller)
}

const UNIT: &str = r#"
schema = 2
[test]
default = "all"
[[test.all.check]]
name = "unit"
tier = "release"
command = ["true"]
"#;

fn plan(world: &LifecycleWorld) -> ExecutionPlan {
    ExecutionPlan::from_json(
        &std::fs::read(
            world
                .worktree
                .join(".devcoordinator/test/current/check-plan.json"),
        )
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn valid_request_survives_an_unrelated_draft_without_hiding_its_errors() {
    let world = LifecycleWorld::new();
    let config = world.worktree.join(".devcoordinator.toml");
    for (invalid, hint) in [
        (r#"requires=["not-defined"]"#, "missing"),
        (r#"tier_hint="release""#, "Unknown check field"),
    ] {
        let document = format!(
            r#"{UNIT}
[[test.draft.check]]
name="later"
tier="release"
command=["true"]
{invalid}
"#
        );
        std::fs::write(&config, &document).unwrap();
        assert!(
            devcoordinator2_control::repository_config::validate_test_config(&world.worktree)
                .is_err()
        );
        let started = start(&world, json!({"test":"all","checks":["unit"]}))
            .expect("an unrelated draft cannot prevent the selected unit check");
        let selected = plan(&world);
        assert_eq!(
            selected.config_digest,
            lower_hex(&Sha256::digest(document.as_bytes()))
        );
        assert_eq!(selected.checks.len(), 1);
        assert_eq!(selected.checks[0].name, "unit");
        assert_eq!(started.proof, ApiProofKind::Selected);
        assert!(!started.readiness_eligible);
        assert_eq!(started.config_diagnostics.len(), 1);
        assert_eq!(started.config_diagnostics[0].field, "test.draft.check[0]");
        assert!(started.config_diagnostics[0].message.contains(hint));
        assert_eq!(started.config_digest, selected.config_digest);
        let attached = start(&world, json!({"checks":["unit"]})).unwrap();
        assert!(attached.attached);
        assert_eq!(attached.run_id, started.run_id);
        assert_eq!(attached.config_diagnostics, started.config_diagnostics);
        world.systemd.finish(&started.unit);
        world.wait_status(TestStatus::Passed);
    }
}

#[test]
fn warnings_are_bounded_and_never_repeat_untrusted_keys_or_values() {
    let world = LifecycleWorld::new();
    let config = world.worktree.join(".devcoordinator.toml");
    let mut document = format!(
        r#"{UNIT}
[test."!private-label"]
timeout_seconds = -1
"#
    );
    for index in 0..24 {
        document.push_str(&format!(
            r#"
[[test.extra-{index}.check]]
name="later"
tier="release"
command=["true","private-argument"]
private_field="private-value"
"#
        ));
    }
    std::fs::write(&config, document).unwrap();
    let started = start(&world, json!({})).unwrap();
    assert_eq!(started.config_diagnostics.len(), 16);
    assert_eq!(started.config_diagnostics[0].field, "test");
    assert!(started.config_diagnostics[15].message.contains("omitted"));
    assert!(!serde_json::to_string(&started).unwrap().contains("private"));
    world.systemd.finish(&started.unit);
    world.wait_status(TestStatus::Passed);
    // The warning budget must never skip validation of a later selected test.
    assert_eq!(
        start(&world, json!({"test":"extra-9"})).unwrap_err().code,
        ErrorCode::RepositoryConfigInvalid
    );
    std::fs::write(&config, UNIT).unwrap();
    let clean = start(&world, json!({})).unwrap();
    assert!(clean.config_diagnostics.is_empty());
    assert!(
        serde_json::to_value(&clean)
            .unwrap()
            .get("config_diagnostics")
            .is_none()
    );
    world.systemd.finish(&clean.unit);
    world.wait_status(TestStatus::Passed);
}

#[test]
fn default_start_and_exact_retry_keep_the_original_document_identity() {
    let world = LifecycleWorld::new();
    let diagnostic_key = "API_TOKEN";
    let marker = format!("fixture-label-{}", std::process::id());
    let document = format!(
        r#"{UNIT}
[[test.unfinished.check]]
name = "later"
tier = "release"
command = ["true", "private-argument"]
env = {{{diagnostic_key} = "{marker}"}}
"#
    );
    std::fs::write(world.worktree.join(".devcoordinator.toml"), &document).unwrap();
    world.systemd.next_exit.store(1, Ordering::SeqCst);
    let origin = start(&world, json!({})).unwrap();
    assert_eq!(origin.test, "all");
    assert_eq!(origin.proof, ApiProofKind::Complete);
    assert!(origin.readiness_eligible);
    assert_eq!(origin.config_diagnostics.len(), 1);
    let response = serde_json::to_string(&origin).unwrap();
    assert!(!response.contains("private-"));
    assert!(!response.contains(diagnostic_key));
    assert!(!response.contains(&marker));
    let digest = lower_hex(&Sha256::digest(document.as_bytes()));
    assert_eq!(plan(&world).config_digest, digest);
    world.systemd.finish(&origin.unit);
    world.wait_status(TestStatus::Failed);
    let retry = world
        .lifecycle
        .retry(
            serde_json::from_value(json!({
                "path":world.worktree, "run_id":origin.run_id, "check":"unit"
            }))
            .unwrap(),
            &world.caller,
        )
        .unwrap();
    assert_eq!(retry.test, origin.test);
    assert_eq!(retry.config_diagnostics, origin.config_diagnostics);
    assert_eq!(retry.proof, ApiProofKind::Retry);
    assert_eq!(retry.origin_run_id.as_ref(), Some(&origin.run_id));
    assert!(!retry.readiness_eligible);
    assert_eq!(plan(&world).config_digest, digest);
    world.systemd.finish(&retry.unit);
    world.wait_status(TestStatus::Passed);
}

#[test]
fn malformed_defaults_are_never_silently_substituted_and_selected_settings_are_required() {
    let world = LifecycleWorld::new();
    let config = world.worktree.join(".devcoordinator.toml");
    let document = format!(
        r#"{UNIT}
[test.draft]
timeout_seconds=100
[[test.draft.check]]
name="later"
tier="release"
command=["true"]
requires=["missing"]
"#
    )
    .replace("default = \"all\"", "default = \"draft\"");
    for default in ["default = \"draft\"", ""] {
        std::fs::write(&config, document.replace("default = \"draft\"", default)).unwrap();
        assert_eq!(
            start(&world, json!({})).unwrap_err().code,
            ErrorCode::RepositoryConfigInvalid
        );
    }
    let composed = json!({"targets":["all","draft"],"checks":["all/unit"]});
    let started = start(&world, composed.clone()).unwrap();
    assert_eq!(started.targets, ["all", "draft"]);
    assert_eq!(started.config_diagnostics[0].field, "test.draft.check[0]");
    let selected = plan(&world);
    assert_eq!(selected.checks.len(), 1);
    assert_eq!(
        selected.checks[0].display_name.as_deref(),
        Some("all / unit")
    );
    world.systemd.finish(&started.unit);
    world.wait_status(TestStatus::Passed);
    std::fs::write(
        &config,
        document.replace("timeout_seconds=100", "timeout_seconds=0"),
    )
    .unwrap();
    assert_eq!(
        start(&world, composed).unwrap_err().code,
        ErrorCode::RepositoryConfigInvalid
    );
    let isolated = start(&world, json!({"test":"all"})).unwrap();
    assert_eq!(isolated.config_diagnostics[0].field, "test.draft");
    assert_eq!(isolated.test, "all");
    world.systemd.finish(&isolated.unit);
    world.wait_status(TestStatus::Passed);
}

const SCOPED_GRAPH: &str = r#"
schema = 2
[test.all]
env = { MODE = "selected" }
[[test.all.check]]
name="prepare"
tier="development"
phase="setup"
command=["true"]
[[test.all.check]]
name="build"
tier="development"
after=["prepare"]
command=["true"]
produces=["target/output.bin"]
[[test.all.check]]
name="guard"
tier="development"
role="preflight"
invalidates=["build","draft"]
command=["true"]
[[test.all.check]]
name="unit"
tier="development"
consumes=[{check="build",path="target/output.bin"}]
cases=[{id="first",args=[]},{id="second",args=[]}]
case_command=["true"]
[[test.all.check]]
name="clean"
tier="release"
phase="cleanup"
after=["unit","draft"]
command=["true"]
[[test.all.check]]
name="finish"
tier="release"
phase="cleanup"
after=["clean"]
command=["true"]
[[test.all.check]]
name="draft"
tier="release"
command=["true"]
unused_field="private-payload"
[[test.all.check]]
name="draft-clean"
tier="release"
phase="cleanup"
after=["draft"]
command=["true"]
"#;

#[test]
fn selected_cases_and_lower_tiers_keep_producers_preflights_and_applicable_cleanup() {
    let world = LifecycleWorld::new();
    let document = format!(
        r#"{SCOPED_GRAPH}
[test.extra]
env = {{ MODE = "outside" }}
[[test.extra.check]]
name="unit"
tier="release"
command=["true"]
"#
    );
    let config = world.worktree.join(".devcoordinator.toml");
    let complete = document.replace(r#"unused_field="private-payload""#, "");
    for fields in [
        json!({"test":"all","checks":["unit"]}),
        json!({"test":"all","tier":"development"}),
        json!({"targets":["extra","all"],"cases":{"all/unit":["second"]}}),
    ] {
        std::fs::write(&config, &document).unwrap();
        let started = start(&world, fields.clone()).unwrap();
        assert!(!started.readiness_eligible);
        assert_eq!(started.config_diagnostics.len(), 1);
        assert_eq!(started.config_diagnostics[0].field, "test.all.check[6]");
        assert!(
            !serde_json::to_string(&started)
                .unwrap()
                .contains("private-payload")
        );
        let selected = plan(&world);
        let checks = selected
            .checks
            .iter()
            .map(|check| (check.source_name.as_deref().unwrap_or(&check.name), check))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            checks.keys().copied().collect::<Vec<_>>(),
            ["build", "clean", "finish", "guard", "prepare", "unit"]
        );
        assert_eq!(checks["build"].after, [checks["prepare"].name.clone()]);
        assert_eq!(checks["build"].requires, [checks["guard"].name.clone()]);
        assert_eq!(checks["guard"].invalidates, [checks["build"].name.clone()]);
        assert_eq!(checks["unit"].requires, [checks["build"].name.clone()]);
        assert_eq!(checks["clean"].after, [checks["unit"].name.clone()]);
        assert_eq!(checks["finish"].after, [checks["clean"].name.clone()]);
        if fields.get("targets").is_some() {
            assert_eq!(started.targets, ["all", "extra"]);
            assert_eq!(selected.case_selection[&checks["unit"].name], ["second"]);
            assert!(checks.values().all(|check| check.env["MODE"] == "selected"));
            let canonical = json!({"targets":started.targets,"cases":selected.case_selection});
            let attached = start(&world, canonical).unwrap();
            assert!(attached.attached);
            assert_eq!(attached.run_id, started.run_id);
            assert_eq!(attached.config_diagnostics, started.config_diagnostics);
        }
        world.systemd.finish(&started.unit);
        world.wait_status(TestStatus::Passed);
        std::fs::write(&config, &complete).unwrap();
        let valid = start(&world, fields).unwrap();
        assert!(valid.config_diagnostics.is_empty());
        let original = plan(&world);
        assert_eq!(original.checks, selected.checks);
        assert_ne!(original.config_digest, selected.config_digest);
        world.systemd.finish(&valid.unit);
        world.wait_status(TestStatus::Passed);
    }
}

#[test]
fn unrelated_cycles_cannot_hide_a_qualification_or_change_its_target() {
    let world = LifecycleWorld::new();
    let config = world.worktree.join(".devcoordinator.toml");
    let document = format!(
        r#"{UNIT}
[[test.all.check]]
name="gate"
tier="release"
phase="qualification"
role="preflight"
expect_failure=true
expected_failure="sha256:{}"
qualification_of="unit"
invalidates=["unit"]
command=["true"]
[[test.all.check]]
name="first"
tier="release"
after=["second"]
command=["true"]
[[test.all.check]]
name="second"
tier="release"
after=["first"]
command=["true"]
"#,
        "a".repeat(64)
    );
    std::fs::write(&config, &document).unwrap();
    let fields = json!({"checks":["unit"]});
    let started = start(&world, fields.clone()).unwrap();
    assert_eq!(started.config_diagnostics.len(), 1);
    assert!(started.config_diagnostics[0].message.contains("cycle"));
    let checks = plan(&world).checks;
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[0].requires, ["gate"]);
    assert_eq!(checks[1].qualification_of.as_deref(), Some("unit"));
    world.systemd.finish(&started.unit);
    world.wait_status(TestStatus::Passed);
    for (before, after) in [
        ("invalidates=[\"unit\"]", "invalidates=['second']"),
        ("expect_failure=true", "expect_failure=false"),
        ("name=\"second\"", "name=\"second\"\ninvalidates=['unit']"),
    ] {
        std::fs::write(&config, document.replace(before, after)).unwrap();
        assert_eq!(
            start(&world, fields.clone()).unwrap_err().code,
            ErrorCode::RepositoryConfigInvalid
        );
    }
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 1);
}

#[test]
fn database_phases_remain_admitted_at_the_declared_tier_and_names_stay_reserved() {
    let docker = Arc::new(PostgresDocker::new());
    let world = LifecycleWorld::with_docker(docker.clone());
    let config = world.worktree.join(".devcoordinator.toml");
    let document = r#"schema = 2
[test.all.postgres]
image="postgres:18"
user="app"
database="app_test"
[[test.all.check]]
name="draft"
tier="release"
command=["true"]
requires=["missing"]
[[test.all.check]]
name="unit"
tier="release"
command=["true"]
"#;
    std::fs::write(&config, document).unwrap();
    let suffix = &lower_hex(&Sha256::digest(b"default"))[..16];
    let setup = format!("postgres-setup-{suffix}");
    let cleanup = format!("postgres-cleanup-{suffix}");
    let refused = start(&world, json!({"checks":[setup],"tier":"development"})).unwrap_err();
    assert_eq!(refused.code, ErrorCode::ParamsInvalid);
    let started = start(&world, json!({"checks":[setup]})).unwrap();
    let checks = plan(&world).checks;
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[0].name, setup);
    assert_eq!(checks[1].name, cleanup);
    assert_eq!(docker.provisioned.load(Ordering::SeqCst), 0);
    execute_admitted_database_setup(&world.capacity, &started, &world.worktree);
    world.systemd.finish(&started.unit);
    world.wait_status(TestStatus::Passed);
    assert_eq!(docker.removed.load(Ordering::SeqCst), 1);
    for reserved in [setup, cleanup] {
        std::fs::write(&config, document.replace("draft", &reserved)).unwrap();
        assert_eq!(
            start(&world, json!({"checks":["unit"]})).unwrap_err().code,
            ErrorCode::RepositoryConfigInvalid
        );
    }
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 1);
}

#[test]
fn malformed_execution_inputs_and_ambiguous_relationships_still_prevent_a_start() {
    let world = LifecycleWorld::new();
    let config = world.worktree.join(".devcoordinator.toml");
    let request = json!({"test":"all","checks":["unit"]});
    for (before, after) in [
        ("schema = 2", "schema = 1"),
        ("schema = 2", "schema = 2\nextra_root = true"),
        ("[test.all]", "[test]\ndefault='missing'\n[test.all]"),
        ("[test.all]", "[test]\ndefault=[]\n[test.all]"),
        ("[test.all]", "[test.all]\nunknown = 3"),
        ("[test.all]", "[test.all]\ntimeout_seconds = 0"),
        ("[test.all]", "[test.all]\ncwd='../outside'"),
        ("[test.all]", "[test.all]\npostgres = { image = 'invalid' }"),
        ("MODE", "API_TOKEN"),
        (
            "name=\"prepare\"\ntier=\"development\"",
            "name='prepare'\ntier='release'",
        ),
        (
            "name=\"guard\"\ntier=\"development\"",
            "name='guard'\ntier='release'",
        ),
        ("name=\"build\"", "name='build'\nrequires=['guard']"),
        ("name=\"draft\"", "name=\"unit\""),
        ("name=\"prepare\"", "name=\"prepare\"\nunknown = true"),
        ("name=\"guard\"", "name=\"guard\"\nunknown = true"),
        ("name=\"clean\"", "name=\"clean\"\nunknown = true"),
        ("name=\"finish\"", "name=\"finish\"\nunknown = true"),
        ("name=\"unit\"", "name=\"unit\"\nunknown = true"),
        ("name=\"build\"", "name=\"build\"\nrequires=['draft']"),
        ("name=\"prepare\"", "name=\"prepare\"\nafter=['unit']"),
        ("path=\"target/output.bin\"", "path=\"missing.bin\""),
        ("after=[\"prepare\"]", "after=['missing']"),
        (
            "invalidates=[\"build\",\"draft\"]",
            "invalidates=['build','missing']",
        ),
        ("invalidates=[\"build\",\"draft\"]", "invalidates='build'"),
        ("after=[\"unit\",\"draft\"]", "after=['unit','missing']"),
        ("name=\"draft\"", "name=\"draft\"\nphase='cleanup'"),
        ("name=\"draft\"", "name=\"draft\"\nqualification_of='unit'"),
    ] {
        let changed = SCOPED_GRAPH.replacen(before, after, 1);
        assert_ne!(changed, SCOPED_GRAPH);
        std::fs::write(&config, changed).unwrap();
        let refused = start(&world, request.clone()).expect_err(after);
        assert_eq!(refused.code, ErrorCode::RepositoryConfigInvalid, "{after}");
    }
    std::fs::write(&config, SCOPED_GRAPH).unwrap();
    for fields in [
        json!({"test":"all"}),
        json!({"test":"all","checks":["draft"]}),
        json!({"test":"all","cases":{"draft":["first"]}}),
        json!({"targets":["all"],"checks":["all/draft"]}),
    ] {
        assert_eq!(
            start(&world, fields).unwrap_err().code,
            ErrorCode::RepositoryConfigInvalid
        );
    }
    for fields in [
        json!({"test":"all","checks":["missing"]}),
        json!({"test":"all","checks":["unit","unit"]}),
        json!({"test":"all","cases":{"unit":["missing"]}}),
        json!({"targets":["all"],"checks":["other/unit"]}),
    ] {
        assert_eq!(
            start(&world, fields).unwrap_err().code,
            ErrorCode::ParamsInvalid
        );
    }
    assert_eq!(world.systemd.starts.load(Ordering::SeqCst), 0);
}
