//! One-shot socket calls exercise the real caller credentials. A terminal
//! summary can be observable while the previous supervisor still owns its slot.
//! Keep the same request and budget until a *different* run is admitted.
use super::*;
use devcoordinator2_api::recovery::{Action, Guidance};
use devcoordinator2_api::results::TestStatus;

fn pin(params: &mut Value, worktree: &Value, test: &Value) -> Result<(), String> {
    ensure!(
        worktree.as_str().is_some_and(|id| !id.is_empty())
            && (params["expected_worktree_id"].is_null()
                || params["expected_worktree_id"] == *worktree),
        "test admission changed or omitted the worktree"
    );
    params["expected_worktree_id"] = worktree.clone();
    // A retry already binds its originating test (including compositions).
    if params.get("run_id").is_none() && params["targets"].as_array().is_none_or(Vec::is_empty) {
        ensure!(
            test.as_str().is_some_and(|id| !id.is_empty())
                && (params["test"].is_null() || params["test"] == *test),
            "test admission changed or omitted the selected test"
        );
        params["test"] = test.clone();
    }
    Ok(())
}

fn held_by_previous(params: &mut Value, response: &Value, prior: &str) -> Result<(), String> {
    let guidance: Guidance = serde_json::from_value(response["error"]["recovery"].clone())
        .map_err(|_| "test contention omitted recovery guidance")?;
    let target = |id: &str, action: Action, operation: &str| {
        let mut matching = guidance.options.iter().filter(|option| option.id == id);
        let option = matching.next()?;
        (matching.next().is_none()
            && option.action == action
            && !option.user_action_required
            && option.operation.as_deref() == Some(operation))
        .then_some(option.target.as_deref())
        .flatten()
    };
    ensure!(
        response["protocol"] == devcoordinator2_api::PROTOCOL_VERSION
            && response["ok"] == false
            && guidance.waitable
            && guidance.retryable
            && matches!(
                guidance.state.as_deref(),
                Some("worktree_busy" | "inputs_changed")
            )
            && guidance.run_id.as_deref() == Some(prior)
            && target("wait-for-current-run", Action::Wait, "test.wait") == Some(prior),
        "test contention did not identify the expected previous run"
    );
    pin(
        params,
        &json!(target("inspect-worktree", Action::Inspect, "test.status")),
        &json!(target("resume-unstarted-test", Action::Retry, "test.start")),
    )
}

fn status(value: &Value) -> Result<TestStatus, String> {
    serde_json::from_value(value["status"].clone()).map_err(|_| "invalid test status".into())
}

pub(super) fn start(
    mut params: Value,
    previous: Option<&str>,
    timeout: Duration,
    mut call: impl FnMut(&str, Value) -> Result<Value, String>,
) -> Result<Value, String> {
    ensure!(
        params["mode"].is_null()
            && params["replace_run_id"].is_null()
            && params["deadline_at"].is_null(),
        "fresh test requires an ordinary start with one admission budget"
    );
    let operation = if params.get("run_id").is_some() {
        "test.retry"
    } else {
        "test.start"
    };
    let deadline = Instant::now() + timeout;
    let deadline_at = (time::OffsetDateTime::now_utc()
        + time::Duration::try_from(timeout).map_err(|e| e.to_string())?)
    .format(&time::format_description::well_known::Rfc3339)
    .map_err(|e| e.to_string())?;
    params["deadline_at"] = json!(deadline_at);
    wait_for_value("a distinct admitted test run", timeout, || {
        ensure!(Instant::now() < deadline, "test admission deadline expired");
        let response = call(operation, params.clone())?;
        if error_code(&response) == Some("worktree_busy") {
            let prior = previous
                .filter(|id| !id.is_empty())
                .ok_or("unexpected test owner")?;
            held_by_previous(&mut params, &response, prior)?;
            ensure!(Instant::now() < deadline, "test admission deadline expired");
            let wait = call(
                "test.wait",
                json!({
                    "path":params["path"], "run_id":prior, "deadline_at":deadline_at
                }),
            )?;
            let result = data(&wait)?;
            ensure_test_run(&result["status"], prior)?;
            ensure!(
                result["completed"] == true
                    && result["timed_out"] == false
                    && status(&result["status"])? != TestStatus::Running,
                "previous run did not finish during the admission wait"
            );
            return Ok(None);
        }
        let started = data(&response)?;
        let run_id = test_run_id(started)?;
        let state = status(started)?;
        ensure!(
            started["superseded_run_id"].is_null(),
            "fresh test start unexpectedly superseded a run"
        );
        pin(&mut params, &started["worktree_id"], &started["test"])?;
        if started["attached"]
            .as_bool()
            .ok_or("test start omitted attached state")?
        {
            // The same retiring handle may already report its final result.
            // Neither that result nor a still-running attachment is a new run.
            ensure!(
                previous == Some(run_id),
                "fresh test start attached to an unexpected run"
            );
            return Ok(None);
        }
        ensure!(
            state == TestStatus::Running,
            "fresh test start did not report running"
        );
        ensure!(
            previous != Some(run_id),
            "fresh test start reused the previous run identity"
        );
        Ok(Some(started.clone()))
    })
}

pub(super) fn finalized_log(
    response: &Value,
    worktree: &str,
    run: &str,
) -> Result<Option<Value>, String> {
    use devcoordinator2_api::results::{TestLogFinalization, TestLogFinalizationStatus as Status};

    let result: TestLogFinalization =
        serde_json::from_value(data(response)?.clone()).map_err(|error| error.to_string())?;
    let [row] = result.runs.as_slice() else {
        return Err("expected exactly one log finalization result".into());
    };
    ensure!(
        result.worktree_id == worktree && row.run_id == run,
        "log finalization returned a different worktree or run"
    );
    match row.status {
        Status::Active => Ok(None),
        Status::AlreadyFinalized => Ok(Some(json!(run))),
        other => Err(format!(
            "expected the supervisor to finalize {run}, got {other:?}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const TREE: &str = "w0123456789abcdef";

    fn ok(data: Value) -> Value {
        json!({"protocol":devcoordinator2_api::PROTOCOL_VERSION, "ok":true, "data":data})
    }

    fn reply(run: &str, state: &str, attached: bool) -> Value {
        ok(
            json!({"run_id":run,"status":state,"attached":attached,"worktree_id":TREE,"test":"database"}),
        )
    }

    fn busy() -> Value {
        let options: Vec<_> = [
            ("wait-for-current-run", "wait", "test.wait", "prior"),
            ("resume-unstarted-test", "retry", "test.start", "database"),
            ("inspect-worktree", "inspect", "test.status", TREE),
        ]
        .into_iter()
        .map(|(id, action, operation, target)| {
            json!({
                "id":id,"action":action,"operation":operation,"target":target,
                "effect":"observe", "prerequisites":[],
                "independent_work_safe":true,"user_action_required":false
            })
        })
        .collect();
        json!({"protocol":devcoordinator2_api::PROTOCOL_VERSION,"ok":false,
            "error":{"code":"worktree_busy","recovery":{
                "class":"conflict","retryable":true,"waitable":true,
                "safe_to_continue":true,"state":"worktree_busy","run_id":"prior",
                "reason":"different selection", "options":options,"field_errors":[]
            }}
        })
    }

    fn waited() -> Value {
        ok(
            json!({"completed":true,"timed_out":false,"status":{"run_id":"prior","status":"failed"}}),
        )
    }

    fn attempt(
        previous: Option<&str>,
        replies: impl IntoIterator<Item = Value>,
    ) -> Result<Value, String> {
        let mut replies = replies.into_iter();
        start(
            json!({"path":"/fixture"}),
            previous,
            Duration::from_secs(3),
            |_, _| Ok(replies.next().expect("unexpected extra request")),
        )
    }

    #[test]
    fn fresh_test_starts_wait_for_retirement_and_bind_the_accepted_identity() {
        let fresh = reply("next", "running", false);
        assert_eq!(attempt(None, [fresh.clone()]).unwrap(), fresh["data"]);
        let previous = [
            "running",
            "passed",
            "failed",
            "cancelled",
            "timed-out",
            "interrupted",
            "superseded",
        ]
        .map(|state| reply("prior", state, true));
        let next = attempt(Some("prior"), previous.into_iter().chain([fresh.clone()])).unwrap();
        assert_eq!(next, fresh["data"]);
        assert!(ensure_test_run(&json!({"run_id":"next","status":"passed"}), "next").is_ok());
        assert!(ensure_test_run(&json!({"run_id":"prior","status":"passed"}), "next").is_err());
        assert!(ensure_test_run(&json!({"status":"passed"}), "next").is_err());
        for invalid in [
            reply("other", "running", true),
            reply("other", "failed", true),
            reply("prior", "running", false),
            reply("next", "passed", false),
            reply("prior", "malformed", true),
            reply("", "running", false),
        ] {
            assert!(attempt(Some("prior"), [invalid]).is_err());
        }
        for (field, value) in [
            ("attached", Value::Null),
            ("superseded_run_id", json!("prior")),
        ] {
            let mut invalid = fresh.clone();
            invalid["data"][field] = value;
            assert!(attempt(Some("prior"), [invalid]).is_err());
        }
        assert!(attempt(None, [reply("unexpected", "running", true)]).is_err());
        let finalized = |state: &str| {
            ok(json!({"worktree_id":TREE,"runs":[{"run_id":"prior","status":state}]}))
        };
        let observed = |reply: Value| finalized_log(&reply, TREE, "prior");
        assert_eq!(observed(finalized("active")).unwrap(), None);
        assert_eq!(
            observed(finalized("already_finalized")).unwrap(),
            Some(json!("prior"))
        );
        for state in [
            "reconciled",
            "run_missing",
            "terminal_history_missing",
            "unverified",
        ] {
            assert!(observed(finalized(state)).is_err());
        }
        let mut wrong = finalized("already_finalized");
        wrong["data"]["runs"][0]["run_id"] = json!("next");
        assert!(observed(wrong).is_err());
        let mut wrong = finalized("active");
        wrong["data"]["worktree_id"] = json!("other");
        assert!(observed(wrong).is_err());
        assert!(observed(ok(json!({"worktree_id":TREE,"runs":[]}))).is_err());
        assert!(observed(busy()).is_err());

        let expired = start(
            json!({"path":"/fixture"}),
            Some("prior"),
            Duration::ZERO,
            |_, _| panic!("expired start"),
        );
        assert!(expired.unwrap_err().contains("deadline"));
    }

    #[test]
    fn distinct_selection_waits_only_for_the_identified_run() {
        let original = json!({"path":"/fixture","test":"database","cases":{"database-cases":["first"]},"tier":"release"});
        let mut requests = Vec::new();
        let mut responses = [busy(), waited(), reply("next", "running", false)].into_iter();
        let admitted = start(
            original.clone(),
            Some("prior"),
            Duration::from_secs(3),
            |op, params| {
                requests.push((op.to_owned(), params));
                Ok(responses.next().expect("unexpected extra request"))
            },
        )
        .unwrap();
        assert_eq!(admitted["run_id"], "next");
        assert_eq!(requests.len(), 3);
        let mut first = original;
        first["deadline_at"] = requests[0].1["deadline_at"].clone();
        assert!(first["deadline_at"].is_string());
        assert_eq!(requests[0], ("test.start".into(), first.clone()));
        assert_eq!(
            requests[1],
            (
                "test.wait".into(),
                json!({
                    "path":"/fixture","run_id":"prior","deadline_at":first["deadline_at"]
                })
            )
        );
        first["expected_worktree_id"] = json!(TREE);
        assert_eq!(requests[2], ("test.start".into(), first));
        // The previous owner of the slot need not be the failed run on
        // which a retry is based. Never replace the origin with the blocker.
        let retry = json!({"path":"/fixture","run_id":"origin","check":"build/verify"});
        let mut held = busy();
        held["error"]["recovery"]["options"][1]["operation"] = json!("test.retry");
        held["error"]["recovery"]["options"][1]["target"] = Value::Null;
        let mut replies = [held, waited(), reply("next", "running", false)].into_iter();
        let mut calls = Vec::new();
        start(
            retry.clone(),
            Some("prior"),
            Duration::from_secs(3),
            |operation, params| {
                calls.push((operation.to_owned(), params));
                Ok(replies.next().expect("surplus retry"))
            },
        )
        .unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[1].0, "test.wait");
        assert_eq!(calls[1].1["run_id"], "prior");
        for i in [0, 2] {
            assert_eq!(calls[i].0, "test.retry");
            assert_eq!(calls[i].1["run_id"], retry["run_id"]);
            assert_eq!(calls[i].1["check"], retry["check"]);
            assert!(calls[i].1.get("test").is_none());
            assert_eq!(calls[i].1["deadline_at"], calls[1].1["deadline_at"]);
        }
        assert_eq!(calls[2].1["expected_worktree_id"], TREE);
        assert!(attempt(None, [busy()]).is_err());
        for (path, value) in [
            ("/error/code", json!("test_start_failed")),
            ("/error/recovery/run_id", json!("other")),
            ("/error/recovery/waitable", json!(false)),
            ("/error/recovery/options/0/target", json!("other")),
            ("/error/recovery/options/0/operation", json!("test.stop")),
            (
                "/error/recovery/options/0/user_action_required",
                json!(true),
            ),
            ("/error/recovery/options/2/target", Value::Null),
        ] {
            let mut held = busy();
            *held.pointer_mut(path).unwrap() = value;
            assert!(attempt(Some("prior"), [held]).is_err());
        }
        for (path, value) in [
            ("/data/status/run_id", json!("other")),
            ("/data/status/status", json!("running")),
            ("/data/completed", json!(false)),
            ("/data/timed_out", json!(true)),
        ] {
            let mut invalid = waited();
            *invalid.pointer_mut(path).unwrap() = value;
            assert!(attempt(Some("prior"), [busy(), invalid]).is_err());
        }
        for field in ["worktree_id", "test"] {
            let mut changed = reply("next", "running", false);
            changed["data"][field] = json!("changed");
            assert!(attempt(Some("prior"), [busy(), waited(), changed]).is_err());
        }
    }
}
