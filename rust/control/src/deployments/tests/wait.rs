//! State changes before subscription and without a publication stay observable.
use super::*;
use crate::cli::{Cli, Invocation};
use crate::control_plane::ControlPlane;
use crate::daemon::{App, PeerCredentials};
use crate::events::{EventService, EventVisibility, NewEvent};
use crate::request_deadline::{WaitContext, WaitDeadline};
use clap::Parser;
use devcoordinator2_api::{ClientContext, RequestEnvelope, ResponseEnvelope};
use serde_json::{Value, json};

pub(super) fn prepare(
    fixture: &RouteWorld,
    id: &str,
    state: devcoordinator2_api::params::DeploymentWaitState,
    events: &EventService,
) -> crate::daemon::DeferredOperation {
    let request = devcoordinator2_api::params::DeploymentWait {
        path: None,
        name: None,
        deployment_id: Some(id.into()),
        state,
        deadline_at: (time::OffsetDateTime::now_utc() + time::Duration::seconds(4))
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap(),
    };
    let params = serde_json::to_value(&request).unwrap();
    let context = WaitContext::new(
        Arc::new(tokio::sync::Semaphore::new(2)),
        WaitDeadline::for_operation("deployment.wait", &params).unwrap(),
    );
    fixture
        .deployments
        .prepare_wait(
            request,
            fixture.caller.clone(),
            events.clone(),
            Arc::new(|| Ok(EventVisibility::unrestricted())),
            context,
        )
        .unwrap()
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

const EDGE_UID: u32 = 100_101;

fn application(fixture: &RouteWorld) -> App {
    let mut config = fixture.deployments.config().clone();
    config.edge_uid = Some(EDGE_UID);
    let plane = ControlPlane::new(config, fixture.world.database.clone())
        .unwrap()
        .with_fixture_deployments(fixture.deployments.clone());
    App::with_executor(Some(EDGE_UID), Arc::new(plane))
}

async fn request(
    app: &App,
    operation: &str,
    params: Value,
    viewer: Option<&str>,
) -> Result<Value, ErrorCode> {
    if viewer.is_none() && matches!(operation, "deployment.status" | "deployment.wait") {
        let Invocation::Remote {
            operation: selected,
            params: parsed,
        } = Cli::try_parse_from([
            "devcoordinator2",
            "call",
            operation,
            "--params",
            &params.to_string(),
        ])
        .unwrap()
        .into_invocation()
        .unwrap()
        else {
            panic!("expected a remote read")
        };
        assert_eq!(operation, selected);
        assert_eq!(parsed, params);
        let tool = devcoordinator2_api::mcp_tool(&operation.replace('.', "_")).unwrap();
        (tool.validate_params)(&parsed).unwrap();
        assert_eq!(tool.transform.apply(parsed), params);
    }
    let response = app
        .dispatch(
            RequestEnvelope {
                protocol: 3,
                id: "status".into(),
                operation: operation.into(),
                params,
                client: ClientContext {
                    kind: if viewer.is_some() {
                        devcoordinator2_api::ClientKind::Edge
                    } else {
                        devcoordinator2_api::ClientKind::Other
                    },
                    identity: viewer.map(str::to_owned),
                    ..Default::default()
                },
            },
            PeerCredentials {
                pid: 1,
                uid: viewer.map_or_else(|| rustix::process::getuid().as_raw(), |_| EDGE_UID),
                gid: rustix::process::getgid().as_raw(),
            },
        )
        .await;
    match response {
        ResponseEnvelope::Success { data, .. } => Ok(data),
        ResponseEnvelope::Failure { error, .. } => Err(error.code),
    }
}

fn deadline(seconds: i64) -> String {
    (time::OffsetDateTime::now_utc() + time::Duration::seconds(seconds))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

fn lookalike(fixture: &RouteWorld, domain: &str) -> PathBuf {
    let other = fixture
        .world
        ._temporary
        .path()
        .join(domain)
        .join("repository");
    std::fs::create_dir_all(&other).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&other)
            .status()
            .unwrap()
            .success()
    );
    let source =
        std::fs::read_to_string(fixture.world.worktree.join(".devcoordinator.toml")).unwrap();
    std::fs::write(
        other.join(".devcoordinator.toml"),
        source.replace("domain=\"app\"", &format!("domain=\"{domain}\"")),
    )
    .unwrap();
    other
}

#[test]
fn dispatch_reports_the_live_generation_while_source_reads_are_blocked() {
    let fixture = RouteWorld::new("worktree");
    let first = fixture.apply().unwrap();
    let id = &first.deployment_id;
    let app = application(&fixture);
    let other = lookalike(&fixture, "similar");
    let peer = json!({"path":other,"name":"web"});
    let rt = runtime();
    let missing = rt.block_on(request(&app, "deployment.status", peer.clone(), None));
    assert_eq!(missing.unwrap_err(), ErrorCode::DeploymentNotFound);
    assert!(
        fixture
            .deployments
            .registry
            .registered_worktree(&other)
            .unwrap()
            .is_none()
    );
    let second = fixture
        .deployments
        .apply(other.to_str(), Some("web"), None, &fixture.caller)
        .unwrap();
    assert_ne!(second.repository_id, first.repository_id);
    assert_ne!(second.deployment_id, *id);
    let (release, blocked) = std::sync::mpsc::channel();
    let (entered, started) = tokio::sync::oneshot::channel();
    *fixture.git.snapshot_hook.lock().unwrap() = Some(Box::new(move |_| {
        let _ = entered.send(());
        let _ = blocked.recv_timeout(Duration::from_secs(15));
    }));
    rt.block_on(async {
        let status = request(&app, "deployment.status", json!({"deployment_id":id}), None);
        let applied = async {
            started.await.unwrap();
            request(
                &app,
                "deployment.wait",
                json!({
                    "path":fixture.world.worktree, "name":"web@worktree",
                    "state":"applied", "deadline_at":deadline(3)
                }),
                None,
            )
            .await
        };
        let results = tokio::time::timeout(Duration::from_secs(6), async {
            tokio::join!(status, applied)
        })
        .await;
        let repeat = request(&app, "deployment.status", json!({"deployment_id":id}), None)
            .await
            .unwrap();
        let runtime_only = request(
            &app,
            "deployment.status",
            json!({"deployment_id":id, "runtime_only":true}),
            None,
        )
        .await
        .unwrap();
        let route = request(
            &app,
            "deployment.wait",
            json!({"deployment_id":id, "state":"route_acknowledged","deadline_at":deadline(3)}),
            None,
        )
        .await
        .unwrap();
        let unrelated = request(&app, "deployment.status", peer, None)
            .await
            .unwrap();
        fixture.change();
        release.send(()).unwrap();
        let fresh = request(
            &app,
            "deployment.wait",
            json!({"deployment_id":id, "state":"source_checked","deadline_at":deadline(8)}),
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            fresh["status"]["readiness"]["source_state"],
            "changed_since_apply"
        );
        assert_eq!(unrelated["deployment_id"], second.deployment_id);
        assert_eq!(unrelated["readiness"]["ready"], true);
        let (status, applied) = results.expect("a blocked source must not hide runtime identity");
        let status = status.unwrap();
        let applied = applied.unwrap();
        assert_eq!(applied["completed"], true);
        assert_eq!(status["readiness"]["source_check_limit"], "timed_out");
        assert_eq!(repeat["readiness"]["source_check_limit"], "busy");
        assert_eq!(runtime_only["readiness"]["source_check_limit"], "skipped");
        for result in [
            &status,
            &applied["status"],
            &repeat,
            &runtime_only,
            &route["status"],
        ] {
            assert_eq!(result["deployment_id"], *id);
            assert_eq!(result["current_generation"], 1);
            assert_eq!(result["route_port"], first.route_port.unwrap());
            assert_eq!(result["readiness"]["source_state"], "unknown");
            assert_eq!(result["readiness"]["pending_apply"], Value::Null);
            assert_eq!(result["readiness"]["ready"], false);
        }
    });
}

#[test]
fn dispatch_checks_real_bytes_of_the_retained_origin_and_preserves_rollback() {
    let mut fixture = RouteWorld::new("checkout");
    fixture.deployments.git = Arc::new(GitCli);
    let linked = linked_candidate(&fixture);
    let first = fixture.apply().unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(&linked)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let payload = linked.join("sample.bin");
    std::fs::write(&payload, vec![23_u8; 8 * 1024 * 1024]).unwrap();
    git(&["add", "sample.bin"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "Large source",
    ]);
    let candidate = devcoordinator2_api::params::DeploymentCandidateSource {
        path: linked.to_string_lossy().into_owned(),
        commit: git(&["rev-parse", "HEAD"]),
    };
    let id = &first.deployment_id;
    let applied = fixture
        .deployments
        .apply_with_candidate(None, None, Some(id), Some(&candidate), &fixture.caller)
        .unwrap();
    assert_eq!(applied.current_generation, Some(2));
    assert_ne!(applied.generation_source_worktree_id, applied.worktree_id);
    let app = application(&fixture);
    let runtime = runtime();
    let observe = |operation, params| {
        runtime
            .block_on(request(&app, operation, params, None))
            .unwrap()
    };
    let by_name = json!({"path":fixture.world.worktree,"name":"web@checkout","runtime_only":true});
    for selector in [by_name, json!({"deployment_id":id,"runtime_only":true})] {
        let live = observe("deployment.status", selector);
        assert_eq!(live["deployment_id"], *id);
        assert_eq!(live["current_generation"], 2);
        assert_eq!(live["previous_generation"], 1);
        assert_eq!(live["route_port"], first.route_port.unwrap());
        assert_eq!(
            live["generation_source_worktree_id"],
            applied
                .generation_source_worktree_id
                .as_ref()
                .unwrap()
                .as_str()
        );
        assert_eq!(live["readiness"]["source_check_limit"], "skipped");
        assert_eq!(live["readiness"]["ready"], false);
    }
    let full = || {
        observe(
            "deployment.wait",
            json!({
                "path":fixture.world.worktree,"name":"web","state":"source_checked","deadline_at":deadline(40)
            }),
        )
    };
    assert_eq!(full()["status"]["readiness"]["source_state"], "current");
    // Make the edit invisible to Git status and keep the same length.
    git(&["update-index", "--assume-unchanged", "sample.bin"]);
    std::fs::write(&payload, vec![24_u8; 8 * 1024 * 1024]).unwrap();
    assert!(git(&["status", "--porcelain"]).is_empty());
    let changed = full();
    assert_eq!(
        changed["status"]["readiness"]["source_state"],
        "changed_since_apply"
    );
    assert_eq!(changed["status"]["readiness"]["ready"], false);
    assert_eq!(changed["status"]["current_generation"], 2);
    let restored = fixture
        .deployments
        .rollback(None, None, Some(id), &fixture.caller)
        .unwrap();
    assert_eq!(restored.rolled_back_from, Some(2));
    assert_eq!(restored.rolled_back_to, Some(1));
    assert_eq!(restored.current_generation, Some(3));
    assert_eq!(restored.route_port, first.route_port);
    let restored = full();
    assert_eq!(restored["status"]["current_generation"], 3);
    assert_eq!(restored["status"]["readiness"]["source_state"], "current");
}

#[test]
fn status_and_wait_recheck_the_viewer_after_a_slow_read() {
    let fixture = RouteWorld::new("worktree");
    let first = fixture.apply().unwrap();
    let id = &first.deployment_id;
    let app = application(&fixture);
    let other = lookalike(&fixture, "foreign");
    let second = fixture
        .deployments
        .apply(other.to_str(), Some("web"), None, &fixture.caller)
        .unwrap();
    assert_ne!(second.repository_id, first.repository_id);
    let viewer = "viewer@example.test";
    let granted = json!({"email":viewer,"deployment_id":id,"role":"viewer"});
    let remove = json!({"email":viewer,"deployment_id":id});
    runtime().block_on(async {
        request(&app, "user.invite", json!({"email":viewer}), None)
            .await
            .unwrap();
        request(
            &app,
            "user.accept_invitation",
            json!({"email":viewer}),
            Some(viewer),
        )
        .await
        .unwrap();
        for operation in ["deployment.status", "deployment.wait"] {
            request(&app, "grant.set", granted.clone(), None)
                .await
                .unwrap();
            let foreign = json!({"deployment_id":second.deployment_id,"runtime_only":true});
            assert_eq!(
                request(&app, "deployment.status", foreign, Some(viewer))
                    .await
                    .unwrap_err(),
                ErrorCode::PermissionDenied
            );
            assert_eq!(
                request(
                    &app,
                    "deployment.wait",
                    json!({"deployment_id":second.deployment_id,"state":"applied","deadline_at":deadline(3)}),
                    Some(viewer),
                )
                .await
                .unwrap_err(),
                ErrorCode::PermissionDenied
            );
            let fast = json!({"deployment_id":id,"runtime_only":true});
            assert_eq!(
                request(&app, "deployment.status", fast.clone(), Some(viewer))
                    .await
                    .unwrap()["deployment_id"],
                *id
            );
            let (entered, started) = tokio::sync::oneshot::channel();
            let (release, blocked) = std::sync::mpsc::channel();
            *fixture.git.snapshot_hook.lock().unwrap() = Some(Box::new(move |_| {
                let _ = entered.send(());
                let _ = blocked.recv_timeout(Duration::from_secs(8));
            }));
            let mut params = json!({"deployment_id":id});
            if operation == "deployment.wait" {
                params["state"] = json!("ready");
                params["deadline_at"] = json!(deadline(8));
            }
            let revoke = async {
                tokio::time::timeout(Duration::from_secs(5), started)
                    .await
                    .unwrap()
                    .unwrap();
                request(&app, "grant.remove", remove.clone(), None)
                    .await
                    .unwrap();
                release.send(()).unwrap();
            };
            let (result, ()) = tokio::join!(request(&app, operation, params, Some(viewer)), revoke);
            assert_eq!(result.unwrap_err(), ErrorCode::PermissionDenied);
            assert_eq!(
                request(&app, "deployment.status", fast, Some(viewer))
                    .await
                    .unwrap_err(),
                ErrorCode::PermissionDenied
            );
        }
    });
}

#[test]
fn concurrent_patient_reads_leave_room_for_other_runtime_observers() {
    let fixture = RouteWorld::new("worktree");
    let first = fixture.apply().unwrap();
    let app = application(&fixture);
    let deployments = (0..4)
        .map(|index| {
            let path = lookalike(&fixture, &format!("peer-{index}"));
            fixture
                .deployments
                .apply(path.to_str(), Some("web"), None, &fixture.caller)
                .unwrap()
        })
        .collect::<Vec<_>>();
    runtime().block_on(async {
        let mut readers = Vec::new();
        for deployment in deployments {
            let (release, blocked) = std::sync::mpsc::channel();
            let (entered, started) = tokio::sync::oneshot::channel();
            *fixture.git.snapshot_hook.lock().unwrap() = Some(Box::new(move |_| {
                let _ = entered.send(());
                let _ = blocked.recv_timeout(Duration::from_secs(30));
            }));
            let client = app.clone();
            let reader = tokio::spawn(async move {
                let params = json!({
                    "deployment_id":deployment.deployment_id,
                    "state":"source_checked", "deadline_at":deadline(40)
                });
                request(&client, "deployment.wait", params, None).await
            });
            tokio::time::timeout(Duration::from_secs(5), started)
                .await
                .unwrap()
                .unwrap();
            readers.push((release, reader));
        }
        let status = request(
            &app, "deployment.status", json!({"deployment_id":first.deployment_id}), None,
        )
        .await
        .unwrap();
        assert_eq!(status["readiness"]["source_check_limit"], "busy");
        let applied = request(
            &app,
            "deployment.wait",
            json!({"deployment_id":first.deployment_id,"state":"applied","deadline_at":deadline(3)}),
            None,
        )
        .await
        .unwrap();
        assert_eq!(applied["status"]["deployment_id"], first.deployment_id);
        assert_eq!(applied["status"]["readiness"]["source_check_limit"], "skipped");
        for (release, reader) in readers {
            release.send(()).unwrap();
            let result = reader.await.unwrap().unwrap();
            assert_eq!(result["status"]["readiness"]["source_state"], "current");
        }
    });
}

#[test]
fn patient_source_checks_stop_on_deadline_and_real_socket_disconnect() {
    let fixture = RouteWorld::new("worktree");
    let first = fixture.apply().unwrap();
    let socket = fixture.deployments.config().socket_path.clone();
    let app = Arc::new(application(&fixture));
    runtime().block_on(async {
        let endpoint = crate::daemon::DaemonEndpoint::bind(&socket).await.unwrap();
        let (shutdown, mut stop) = tokio::sync::watch::channel(false);
        let server = tokio::spawn(async move { endpoint.serve(&mut stop, app).await });
        let check = |seconds| {
            let socket = socket.clone();
            let params = json!({"deployment_id":first.deployment_id,"state":"source_checked","deadline_at":deadline(seconds)});
            tokio::spawn(async move {
                crate::client::call(&socket, "deployment.wait", params, ClientContext::default())
                    .await.unwrap()
            })
        };
        let elapsed = |reply| {
            let ResponseEnvelope::Failure { error, .. } = reply else {
                panic!("an incomplete comparison cannot satisfy the wait")
            };
            assert_eq!(error.code, ErrorCode::WaitDeadlineReached);
        };
        for disconnect in [true, false] {
            let (entered, started) = tokio::sync::oneshot::channel();
            let (stopped, cancelled) = tokio::sync::oneshot::channel();
            *fixture.git.snapshot_hook.lock().unwrap() = Some(Box::new(move |stop| {
                let _ = entered.send(());
                let limit = Instant::now() + Duration::from_secs(8);
                while !stop.load(Ordering::Acquire) && Instant::now() < limit {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let _ = stopped.send(stop.load(Ordering::Acquire));
            }));
            elapsed(check(-1).await.unwrap());
            assert!(fixture.git.snapshot_hook.lock().unwrap().is_some());
            let first_read = check(if disconnect { 30 } else { 2 });
            tokio::time::timeout(Duration::from_secs(4), started).await.unwrap().unwrap();
            if disconnect {
                // A concurrent observer cannot start a second scan or reuse the
                // first observer's unverified data.
                elapsed(check(1).await.unwrap());
                first_read.abort();
                assert!(first_read.await.unwrap_err().is_cancelled());
            } else {
                elapsed(tokio::time::timeout(Duration::from_secs(4),first_read).await.unwrap().unwrap());
            }
            assert!(tokio::time::timeout(Duration::from_secs(3),cancelled).await.unwrap().unwrap());
            let ResponseEnvelope::Success { data, .. } = check(6).await.unwrap() else {
                panic!("a new observer must be able to perform a fresh comparison")
            };
            assert_eq!(data["status"]["readiness"]["source_state"], "current");
        }
        shutdown.send(true).unwrap();
        server.await.unwrap().unwrap();
    });
}

#[test]
fn deployment_wait_rechecks_after_subscribing_when_initial_status_races_change() {
    let fixture = RouteWorld::new("worktree");
    let first = fixture.apply().unwrap();
    fixture.change();
    let git = fixture.git.clone();
    *fixture.git.snapshot_hook.lock().unwrap() = Some(Box::new(move |_| {
        git.snapshot.lock().unwrap().commit = Some("a".repeat(40));
    }));
    let events = EventService::new(fixture.world.database.clone()).unwrap();
    let observed = prepare(
        &fixture,
        &first.deployment_id,
        devcoordinator2_api::params::DeploymentWaitState::SourceCurrent,
        &events,
    );
    runtime().block_on(async {
        let result = tokio::time::timeout(Duration::from_millis(800), observed)
            .await
            .expect("state must be rechecked before waiting for the heartbeat")
            .unwrap();
        assert_eq!(result["completed"], true);
        assert_eq!(result["status"]["readiness"]["pending_apply"], false);
    });
}

fn signal_after_subscription(fixture: &RouteWorld) -> tokio::sync::oneshot::Receiver<()> {
    let git = fixture.git.clone();
    let (checked, received) = tokio::sync::oneshot::channel();
    *fixture.git.snapshot_hook.lock().unwrap() = Some(Box::new(move |_| {
        *git.snapshot_hook.lock().unwrap() = Some(Box::new(move |_| {
            let _ = checked.send(());
        }));
    }));
    received
}

#[test]
fn deployment_wait_heartbeat_observes_source_changes_without_owned_events() {
    let fixture = RouteWorld::new("worktree");
    let first = fixture.apply().unwrap();
    fixture.change();
    let events = EventService::new(fixture.world.database.clone()).unwrap();
    let observed = prepare(
        &fixture,
        &first.deployment_id,
        devcoordinator2_api::params::DeploymentWaitState::SourceCurrent,
        &events,
    );
    let received = signal_after_subscription(&fixture);
    runtime().block_on(async {
        let pending = tokio::spawn(observed);
        tokio::time::timeout(Duration::from_secs(2), received)
            .await
            .unwrap()
            .unwrap();
        // The preceding check captured the changed snapshot before signaling;
        // no declaration or runtime action publishes an event for this edit.
        fixture.git.snapshot.lock().unwrap().commit = Some("a".repeat(40));
        let result = pending.await.unwrap().unwrap();
        assert_eq!(result["completed"], true);
        assert_eq!(result["status"]["readiness"]["pending_apply"], false);
    });
}

#[test]
fn recovery_publishes_after_commits_and_optional_notification_failure_is_safe() {
    for fail_notification in [false, true] {
        let fixture = RouteWorld::new("checkout");
        let first = fixture.apply().unwrap();
        let events = EventService::new(fixture.world.database.clone()).unwrap();
        let callbacks = Arc::new(Mutex::new(Vec::new()));
        let observed_callbacks = callbacks.clone();
        let database = fixture.world.database.clone();
        let route_path = fixture.deployments.config.routes_path();
        let published = events.clone();
        fixture.deployments.set_event_sink(Arc::new(move |event| {
            // A writer can enter: no state transaction is held by delivery.
            database
                .transaction({
                    let id = event.deployment_id.clone();
                    move |connection| {
                        connection.execute(
                            "UPDATE deployments SET updated_at=updated_at WHERE deployment_id=$1",
                            [id],
                        )?;
                        Ok(())
                    }
                })
                .unwrap();
            let route: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&route_path).unwrap()).unwrap();
            assert_eq!(route["routes"][0]["deployment_id"], event.deployment_id);
            observed_callbacks.lock().unwrap().push(event.clone());
            if fail_notification {
                return Err(ProtocolError::new(
                    ErrorCode::InternalError,
                    "fixture notification unavailable",
                ));
            }
            published
                .publish(NewEvent {
                    occurred_at: time::OffsetDateTime::now_utc()
                        .format(&time::format_description::well_known::Rfc3339)
                        .unwrap(),
                    event: devcoordinator2_api::results::OwnedEvent::Deployment(event),
                    dedupe_key: None,
                })
                .map(|_| ())
        }));
        let unit = first.components[0].binding.identity.as_ref().unwrap();
        fixture.systemd.states.lock().unwrap().remove(unit);
        let observed = prepare(
            &fixture,
            &first.deployment_id,
            devcoordinator2_api::params::DeploymentWaitState::Ready,
            &events,
        );
        let received = signal_after_subscription(&fixture);
        runtime().block_on(async {
            let pending = tokio::spawn(observed);
            tokio::time::timeout(Duration::from_secs(2), received)
                .await
                .unwrap()
                .unwrap();
            fixture.deployments.reconcile_routes().unwrap();
            let result = pending.await.unwrap().unwrap();
            assert_eq!(result["completed"], true);
            assert_eq!(result["status"]["readiness"]["ready"], true);
        });
        let callbacks = callbacks.lock().unwrap();
        assert_eq!(callbacks.len(), 1);
        assert_eq!(callbacks[0].kind, "deployment.recovered");
        assert_eq!(callbacks[0].state.as_deref(), Some("running"));
    }
}
