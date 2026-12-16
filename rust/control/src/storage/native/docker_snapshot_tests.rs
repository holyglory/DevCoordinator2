use super::*;
use crate::automation_test_support::Fixture;
use crate::docker::{DockerControl, DockerError, DockerOutput, ExactContainerId, LogFollower};
use crate::storage::native::Backend;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

struct ScriptedEngine(Mutex<VecDeque<DockerOutput>>);

impl DockerControl for ScriptedEngine {
    fn invoke(&self, invocation: DockerInvocation) -> Result<DockerOutput, DockerError> {
        let args = invocation.args();
        assert!(
            args == ["ps", "--all", "--quiet", "--no-trunc"]
                || ((args[0] == "container" || args[0] == "volume") && args[1] == "inspect")
        );
        Ok(self
            .0
            .lock()
            .unwrap()
            .pop_front()
            .expect("bounded snapshot attempts"))
    }

    fn spawn_follow_logs(&self, _: &ExactContainerId) -> Result<LogFollower, DockerError> {
        panic!("container observation must not follow logs")
    }
}

fn reply(stdout: String, stderr: String) -> DockerOutput {
    DockerOutput {
        exit_code: i32::from(!stderr.is_empty()),
        stdout,
        stderr,
        stdout_truncated: false,
        stderr_truncated: false,
    }
}

#[test]
fn consumer_snapshot_discards_partial_inspection_when_a_listed_id_vanishes() {
    let fixture = Fixture::new();
    let id = |letter: &str| letter.repeat(64);
    let gone = id("a");
    let kept = id("b");
    let added = id("c");
    let container = |value: &str, state: &str| {
        serde_json::json!({"id":value,"state":state,"mounts":[],"name":"/fixture",
            "created":"now","finished":"then","image":"fixture","instance":null,
            "repository":null,"deployment":null,"project":null})
    };
    let item = |value: &str, state: &str| container(value, state).to_string();
    let listed = || reply(format!("{gone}\n{kept}\n"), String::new());
    let missing = || {
        reply(
            item(&kept, "exited"),
            format!("Error response from daemon: No such container: {gone}\n"),
        )
    };
    let replay = |script: Vec<DockerOutput>| {
        let engine = Arc::new(ScriptedEngine(Mutex::new(script.into())));
        let backend = HostBackend::with_docker(
            fixture.config.clone(),
            fixture.database.clone(),
            engine.clone(),
        );
        let result = backend.container_rows();
        assert!(engine.0.lock().unwrap().is_empty());
        result
    };
    let observed = replay(vec![
        listed(),
        missing(),
        reply(format!("{kept}\n{added}\n"), String::new()),
        reply(
            format!("{}\n{}\n", item(&kept, "running"), item(&added, "running")),
            String::new(),
        ),
    ])
    .unwrap();
    assert_eq!(observed.len(), 2);
    assert!(observed.iter().all(|row| row["state"] == "running"));
    assert_eq!(observed[1]["id"], added);
    // Discard successful earlier batches too. Their consumers can have
    // changed while a later batch was reporting the missing ID.
    let first = (0..32).map(|n| format!("{n:064x}")).collect::<Vec<_>>();
    let batch = |state: &str| {
        first
            .iter()
            .map(|id| item(id, state))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let observed = replay(vec![
        reply(format!("{}\n{gone}\n", first.join("\n")), String::new()),
        reply(batch("exited"), String::new()),
        reply(String::new(), format!("Error: No such object: {gone}\n")),
        reply(first.join("\n"), String::new()),
        reply(batch("running"), String::new()),
    ])
    .unwrap();
    assert_eq!(observed.len(), 32);
    assert!(observed.iter().all(|row| row["state"] == "running"));
    // A newly arrived consumer must block legacy registration even if
    // the failed partial batch had shown only stopped, unrelated entries.
    let mut consumer = container(&added, "running");
    consumer["mounts"] = serde_json::json!([{"name":"data","type":"volume","source":"/fixture"}]);
    let engine = Arc::new(ScriptedEngine(Mutex::new(VecDeque::from([
        reply(
            serde_json::json!({"name":"data","created":"now"}).to_string(),
            String::new(),
        ),
        listed(),
        missing(),
        reply(format!("{kept}\n{added}\n"), String::new()),
        reply(
            format!("{}\n{}", item(&kept, "exited"), consumer),
            String::new(),
        ),
    ]))));
    let backend =
        HostBackend::with_docker(fixture.config.clone(), fixture.database.clone(), engine);
    let mut context = Context::default();
    context
        .observed
        .insert("legacy".into(), ("repo".into(), "prior".into()));
    let mut volume = backend
        .candidate(
            api::Kind::Volume,
            api::Effect::PermanentData,
            "data".into(),
            Locator::Docker {
                object_type: "volume".into(),
                identity: "data".into(),
                created: "now".into(),
            },
            &context,
        )
        .unwrap();
    volume.owner_deployment = Some("legacy".into());
    assert_eq!(
        backend
            .legacy_group("legacy", &[volume], &context)
            .unwrap_err()
            .message,
        "active_consumer"
    );
    // A selected target is not interchangeable with another consumer. Its
    // exact inspection may precede the refresh that proves it disappeared
    // or became active, and cannot authorize registration in either case.
    for (selected, state, expected) in [
        (&gone, "exited", Some("identity_missing")),
        (&kept, "running", Some("identity_changed")),
        (&kept, "exited", None),
    ] {
        let mut original = container(selected, "exited");
        original["mounts"] = serde_json::json!([
            {"type":"volume","name":"data","source":"/fixture"},
            {"type":"bind","name":null,"source":"/cache"}
        ]);
        let mut latest = original.clone();
        latest["id"] = kept.as_str().into();
        latest["state"] = state.into();
        latest["mounts"].as_array_mut().unwrap().reverse();
        let engine = Arc::new(ScriptedEngine(Mutex::new(VecDeque::from([
            reply(original.to_string(), String::new()),
            listed(),
            missing(),
            reply(format!("{kept}\n{added}\n"), String::new()),
            reply(
                format!("{latest}\n{}", item(&added, "exited")),
                String::new(),
            ),
        ]))));
        let backend =
            HostBackend::with_docker(fixture.config.clone(), fixture.database.clone(), engine);
        let mut target = backend
            .candidate(
                api::Kind::Container,
                api::Effect::RuntimeResource,
                "selected".into(),
                Locator::Docker {
                    object_type: "container".into(),
                    identity: selected.clone(),
                    created: "now".into(),
                },
                &context,
            )
            .unwrap();
        target.owner_deployment = Some("legacy".into());
        let result = backend.legacy_group("legacy", &[target], &context);
        assert_eq!(result.err().map(|error| error.message).as_deref(), expected);
    }
    let mut truncated = missing();
    truncated.stderr_truncated = true;
    let mut clipped = missing();
    clipped.stdout_truncated = true;
    let mut incomplete = container(&kept, "exited");
    incomplete.as_object_mut().unwrap().remove("mounts");
    for script in [
        vec![reply(format!("{kept}\n{kept}\n"), String::new())],
        vec![reply("shortened-id\n".into(), String::new())],
        vec![
            listed(),
            missing(),
            reply(format!("{kept}\n"), String::new()),
            reply(incomplete.to_string(), String::new()),
        ],
        vec![listed(), clipped],
        vec![
            listed(),
            reply(String::new(), format!("Error: No such container: {added}")),
        ],
        vec![
            listed(),
            reply(
                String::new(),
                format!("Error: No such container: {gone}\nprivate dispatcher error"),
            ),
        ],
        vec![
            listed(),
            missing(),
            reply(format!("{added}\n"), String::new()),
        ],
        vec![
            listed(),
            reply(
                format!("{}\n{}", item(&kept, "running"), item(&kept, "running")),
                String::new(),
            ),
        ],
        vec![listed(), missing(), listed()],
        vec![listed(), truncated],
        vec![
            listed(),
            reply(String::new(), "private engine failure".into()),
        ],
        vec![listed(), reply(item(&kept, "running"), String::new())],
        vec![
            listed(),
            missing(),
            reply(format!("{kept}\n"), String::new()),
            reply(String::new(), format!("Error: No such object: {kept}\n")),
        ],
    ] {
        let error = replay(script).unwrap_err();
        assert_eq!(error.message, "docker_observation_incomplete");
    }
}
