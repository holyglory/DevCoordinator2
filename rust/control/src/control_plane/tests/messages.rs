//! Exercise the v3 socket, the real review outbox and the automatic local
//! reminder attachment against an isolated PostgreSQL authority.
use super::*;
use crate::daemon::{App, DaemonEndpoint};
use devcoordinator2_api::{ClientContext, ErrorBody, ResponseEnvelope};
use serde_json::json;
use tokio::sync::watch;

const REPO: &str = "r1111111111111111";
const NOW: time::OffsetDateTime = datetime!(2026-09-03 12:00 UTC);

struct Inbox {
    plane: ControlPlane,
    database: Database,
    socket: PathBuf,
    runtime: tokio::runtime::Runtime,
}

fn with_inbox(check: impl FnOnce(&Inbox)) {
    let root = tempdir().unwrap();
    let database = Database::open(root.path().join("authority.sqlite3")).unwrap();
    database.transaction(|tx| {
        tx.execute_batch(
            "INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at)
                VALUES ('r1111111111111111','/repo','repo','t',1000,'t'),
                       ('r2222222222222222','/other','other','t',1000,'t');
             INSERT INTO worktrees VALUES('w1111111111111111','r1111111111111111','/repo','t','t');
             INSERT INTO agent_messages(message_id,repository_id,kind,subject_id,summary,created_at)
                VALUES ('q0000000000000000','r2222222222222222','sketch.annotation','other','other','2026-09-01T00:00:00Z');",
        )?;
        Ok(())
    }).unwrap();
    let config = config(root.path());
    let socket = config.socket_path.clone();
    let plane = ControlPlane::with_adapters(
        config,
        database.clone(),
        Arc::new(|_: &crate::access::RouteAccessSection| Ok(())),
        Arc::new(crate::platform::FixedClock(NOW)),
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let endpoint = runtime.block_on(DaemonEndpoint::bind(&socket)).unwrap();
    let app = Arc::new(App::with_executor(None, Arc::new(plane.clone())));
    let (shutdown, mut rx) = watch::channel(false);
    let server = runtime.spawn(async move { endpoint.serve(&mut rx, app).await });
    let inbox = Inbox {
        plane,
        database,
        socket,
        runtime,
    };
    check(&inbox);
    shutdown.send(true).unwrap();
    inbox.runtime.block_on(server).unwrap().unwrap();
}

impl Inbox {
    fn call(&self, operation: &str, params: Value) -> Result<Value, ErrorBody> {
        self.call_as(operation, params, ClientContext::default())
    }

    fn call_as(
        &self,
        operation: &str,
        params: Value,
        client: ClientContext,
    ) -> Result<Value, ErrorBody> {
        match self
            .runtime
            .block_on(crate::client::call(&self.socket, operation, params, client))
            .unwrap()
        {
            ResponseEnvelope::Success {
                data,
                agent_messages,
                ..
            } => {
                if operation.starts_with("agent.message.") {
                    assert!(agent_messages.is_none());
                }
                Ok(json!({"data":data,"agent_messages":agent_messages}))
            }
            ResponseEnvelope::Failure { error, .. } => Err(*error),
        }
    }

    fn poll(&self, after_id: Option<&str>, limit: u16) -> results::AgentMessageList {
        let reply = self
            .call(
                "agent.message.poll",
                json!({"repository_id":REPO,"after_id":after_id,"limit":limit}),
            )
            .unwrap();
        serde_json::from_value(reply["data"].clone()).unwrap()
    }

    fn seed(&self, count: i32) {
        self.database.transaction(|tx| {
            tx.execute(
                "INSERT INTO agent_messages(message_id,repository_id,kind,subject_id,summary,created_at)
                    SELECT 'q'||lpad(to_hex(n),16,'0'),$1,'sketch.annotation','sketch','review annotation',
                           '2026-09-02T00:00:00Z' FROM generate_series($2::integer,1,-1) AS n",
                crate::database::params![REPO,count],
            )?;
            Ok(())
        }).unwrap();
    }

    fn reminder(&self, scope: &str) -> String {
        let start = NOW.unix_timestamp_nanos() / 1_000_000 - 100;
        let policy = self
            .call(
                "review.policy.set",
                json!({
                    "repository_id":REPO, "workstream_id":scope, "review_interval_ms":100,
                    "active":true,"window_start_ms":start
                }),
            )
            .unwrap();
        assert_eq!(policy["data"]["due"], true);
        self.plane.deliver_review_reminders().unwrap();
        self.database
            .read(|c| {
                Ok(c.query_row(
                    "SELECT message_id FROM review_reminders
                      WHERE repository_id=$1 AND workstream_key=$2",
                    crate::database::params![REPO, json!(scope).to_string()],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    }
}

fn id(n: usize) -> String {
    format!("q{n:016x}")
}

#[test]
fn full_page_continues_to_a_real_reminder_and_acknowledgement_is_not_a_review() {
    with_inbox(|inbox| {
        inbox.seed(200);
        let reminder = inbox.reminder("later");
        let first = inbox.poll(None, 100);
        assert!(first.has_more);
        assert_eq!(first.messages.len(), 100);
        let cursor = &first.messages[99].message_id;
        let next = inbox.poll(Some(cursor), 100);
        assert_eq!(next.messages.len(), 100);
        assert!(next.has_more);
        for (index, message) in first.messages.iter().chain(&next.messages).enumerate() {
            assert_eq!(message.message_id, id(index + 1));
        }
        // Acknowledge the cursor while a whole pending page still follows it.
        let boundary = json!({"repository_id":REPO,"message_id":cursor});
        inbox.call("agent.message.claim", boundary.clone()).unwrap();
        inbox.call("agent.message.ack", boundary).unwrap();
        assert_eq!(inbox.poll(Some(cursor), 100), next);
        let last = &next.messages[99].message_id;
        let page = inbox.poll(Some(last), 1);
        assert_eq!(page.messages[0].message_id, reminder);
        assert!(!page.has_more);
        let args = json!({"repository_id":REPO,"message_id":reminder});
        let claimed = inbox.call("agent.message.claim", args.clone()).unwrap();
        assert!(claimed["data"]["message"]["claimed_by"].is_string());
        assert_eq!(inbox.poll(Some(last), 1).messages[0].message_id, reminder);
        let acknowledged = inbox.call("agent.message.ack", args).unwrap();
        assert_eq!(acknowledged["data"]["message"]["acknowledged"], true);
        assert!(inbox.poll(Some(last), 1).messages.is_empty());
        assert!(inbox.poll(Some(&reminder), 1).messages.is_empty());
        inbox.plane.deliver_review_reminders().unwrap();
        let status = inbox
            .call(
                "review.policy.status",
                json!({"repository_id":REPO,"workstream_id":"later"}),
            )
            .unwrap();
        assert_eq!(status["data"]["due"], true);
        assert!(status["data"]["last_completed_receipt"].is_null());
        assert!(status["agent_messages"].is_null());
    });
}

#[test]
fn cursor_must_be_a_known_message_of_this_repository() {
    with_inbox(|inbox| {
        inbox.seed(2);
        let rejected = |after_id: &str| {
            inbox
                .call(
                    "agent.message.poll",
                    json!({
                        "repository_id":REPO, "after_id":after_id, "limit":1
                    }),
                )
                .unwrap_err()
        };
        let unknown = rejected(&id(3));
        assert_eq!(unknown.code, ErrorCode::ParamsInvalid);
        assert_eq!(unknown, rejected(&id(0)));
        assert_eq!(unknown, rejected("invalid"));
        let foreign = json!({"repository_id":REPO,"message_id":id(0)});
        assert_eq!(
            inbox
                .call("agent.message.claim", foreign.clone())
                .unwrap_err()
                .code,
            ErrorCode::ConfigurationConflict
        );
        assert_eq!(
            inbox.call("agent.message.ack", foreign).unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        let denied = inbox
            .plane
            .execute(
                "agent.message.poll",
                json!({"repository_id":REPO,"after_id":id(0)}),
                &public("unknown@example.test"),
            )
            .unwrap_err();
        assert_eq!(denied.code, ErrorCode::PermissionDenied);
    });
}

#[test]
fn exactly_one_page_is_terminal_and_a_single_step_does_not_repeat() {
    with_inbox(|inbox| {
        inbox.seed(100);
        let first = inbox.poll(None, 1);
        let second = inbox.poll(Some(&first.messages[0].message_id), 1);
        assert_ne!(first.messages[0].message_id, second.messages[0].message_id);
        assert_eq!(first.messages[0].message_id, id(1));
        assert_eq!(second.messages[0].message_id, id(2));
        assert!(!inbox.poll(None, 100).has_more);
    });
}

#[test]
fn timestamps_use_the_instant_including_submicroseconds_then_the_id() {
    with_inbox(|inbox| {
        inbox.database.transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO agent_messages(message_id,repository_id,kind,subject_id,summary,created_at)
                    SELECT 'q'||lpad(to_hex(n),16,'0'),'r1111111111111111','sketch.annotation','sketch','review annotation',stamp
                    FROM (VALUES
                     (1,'2026-09-02T00:00:00.123456002Z'),(2,'2026-09-02T00:00:00.123456001Z'),
                     (3,'2026-09-02T00:00:00.10Z'),(4,'2026-09-02T01:00:00.1+01:00'),
                     (5,'2026-09-02T00:00:00Z'),(6,'2026-09-02T00:00:00.1001Z')
                    ) AS x(n,stamp);"
            )?;
            Ok(())
        }).unwrap();
        let expected = [5, 3, 4, 6, 2, 1].map(id);
        let all = inbox.poll(None, 6);
        assert_eq!(
            all.messages
                .iter()
                .map(|m| &m.message_id)
                .collect::<Vec<_>>(),
            expected.each_ref()
        );
        assert!(!all.has_more);
        for pair in expected.windows(2) {
            assert_eq!(
                inbox.poll(Some(&pair[0]), 1).messages[0].message_id,
                pair[1]
            );
        }
        let terminal = inbox.poll(Some(&id(1)), 1);
        assert!(terminal.messages.is_empty() && !terminal.has_more);
    });
}

#[test]
fn inspecting_another_scope_cannot_take_its_reminders_even_after_expiry() {
    with_inbox(|inbox| {
        let now = (NOW.unix_timestamp_nanos() / 1_000_000) as u64;
        let first = "00000000-0000-0000-0000-000000000001";
        let other = "00000000-0000-0000-0000-000000000002";
        let client = |id: &str, scope: &str, expiry| ClientContext {
            session: Some(id.to_owned()),
            work: Some(
                serde_json::from_value(json!({
                    "version":1,"native_project_id":"project-native","thread_id":id,
                    "workstream_id":scope, "alarm":{"alarm_namespace":"codex.review.v1",
                        "capability_revision":1,"lease_expires_at":expiry}
                }))
                .unwrap(),
            ),
            ..Default::default()
        };
        let owner = || client(first, "site", now + 5000);
        let visitor = || client(other, "elsewhere", now + 6000);
        let scope = || json!({"repository_id":REPO,"workstream_id":"site"});
        let read = || inbox.call("review.policy.status", scope()).unwrap()["data"].clone();
        let set = json!({"repository_id":REPO,"workstream_id":"site",
            "review_interval_ms":100,"window_start_ms":now-100,"active":true});
        inbox
            .call_as("review.policy.set", set, client(first, "site", now + 1000))
            .unwrap();
        let original = read();
        assert_eq!(original["owner_thread_id"], first);
        let renewed = inbox
            .call_as("review.policy.status", scope(), owner())
            .unwrap();
        assert_eq!(renewed["data"]["lease_expires_at"], now + 5000);
        inbox
            .call_as(
                "review.policy.status",
                scope(),
                client(first, "site", now + 2000),
            )
            .unwrap();
        assert_eq!(read()["lease_expires_at"], now + 5000);
        // Expire only the registration, preserving the original due window.
        inbox
            .database
            .call(|c| {
                c.execute(
                    "UPDATE review_policies SET lease_expires_at=$1 WHERE repository_id=$2",
                    crate::database::params![now - 1, REPO],
                )?;
                Ok(())
            })
            .unwrap();
        inbox.plane.deliver_review_reminders().unwrap();
        let fallback_id = inbox.poll(None, 1).messages[0].message_id.clone();
        let seen = inbox
            .call_as("review.policy.status", scope(), visitor())
            .unwrap();
        assert_eq!(
            read()["owner_thread_id"],
            first,
            "a read stole the expired lease"
        );
        assert!(seen["agent_messages"].is_null());
        inbox
            .call_as(
                "review.policy.set",
                json!({
                    "repository_id":REPO,"workstream_id":"site","active":true,
                    "clock_action":"follow_existing"
                }),
                client(other, "site", now + 6000),
            )
            .unwrap();
        assert_eq!(read()["owner_thread_id"], first);
        assert_eq!(read()["delivery_route"], "agent_messages");
        assert_eq!(inbox.poll(None, 1).messages[0].message_id, fallback_id);
        let same_scope_reader = inbox
            .call_as(
                "plan.overview",
                json!({"repository_id":REPO}),
                client(other, "site", now + 6000),
            )
            .unwrap();
        assert!(same_scope_reader["agent_messages"].is_null());
        let transferred = inbox
            .call_as(
                "review.delivery.register",
                json!({
                    "repository_id":REPO, "workstream_id":"site", "owner_thread_id":other,
                    "mode":"codex_alarm","alarm_namespace":"codex.review.v1",
                    "capability_revision":1,"lease_expires_at":now+7000
                }),
                visitor(),
            )
            .unwrap();
        assert_eq!(transferred["data"]["owner_thread_id"], other);
        inbox
            .call_as("review.policy.status", scope(), owner())
            .unwrap();
        let after = read();
        assert_eq!(after["owner_thread_id"], other);
        for field in [
            "window_start_ms",
            "window_end_ms",
            "clock_hard_stop_at_ms",
            "last_completed_receipt",
        ] {
            assert_eq!(after[field], original[field]);
        }
        let pending = || {
            inbox
                .call(
                    "review.delivery.pending",
                    json!({"alarm_namespace":"codex.review.v1"}),
                )
                .unwrap()["data"]["reminders"]
                .clone()
        };
        let reminders = pending();
        assert_eq!(reminders.as_array().unwrap().len(), 1);
        assert_eq!(reminders[0]["owner_thread_id"], other);
        assert_eq!(pending(), reminders);
        assert!(inbox.poll(None, 1).messages.is_empty());
        // An unrelated read must not claim a policy that never had an alarm.
        inbox.reminder("unassigned");
        let params = json!({"repository_id":REPO,"workstream_id":"unassigned"});
        inbox
            .call_as("review.policy.status", params.clone(), visitor())
            .unwrap();
        assert!(
            inbox.call("review.policy.status", params).unwrap()["data"]["owner_thread_id"]
                .is_null()
        );
        assert!(
            inbox
                .call_as("plan.overview", json!({"repository_id":REPO}), visitor())
                .unwrap()["agent_messages"]
                .is_null()
        );
        assert_eq!(inbox.poll(None, 10).messages.len(), 1);
    });
}

#[test]
fn hidden_reminders_do_not_consume_a_slot_or_reappear_on_claim_or_ordinary_calls() {
    with_inbox(|inbox| {
        inbox.seed(1);
        let inactive = inbox.reminder("inactive");
        let resolved = inbox.reminder("resolved");
        let status = || {
            inbox
                .call("plan.overview", json!({"repository_id":REPO}))
                .unwrap()
        };
        let visible = status();
        assert_eq!(visible["agent_messages"].as_array().unwrap().len(), 2);
        let args = json!({"repository_id":REPO,"message_id":resolved});
        inbox.call("agent.message.claim", args.clone()).unwrap();
        inbox
            .call(
                "review.policy.set",
                json!({
                    "repository_id":REPO,"workstream_id":"inactive",
                    "active":false,"clock_action":"follow_existing"
                }),
            )
            .unwrap();
        inbox
            .database
            .transaction(|tx| {
                assert_eq!(
                    tx.execute(
                        "UPDATE review_reminders SET resolved=1 WHERE message_id=$1",
                        [&resolved]
                    )?,
                    1
                );
                Ok(())
            })
            .unwrap();
        inbox.plane.deliver_review_reminders().unwrap();
        assert!(status()["agent_messages"].is_null());
        let only = inbox.poll(None, 1);
        assert_eq!(only.messages[0].message_id, id(1));
        assert!(!only.has_more);
        for anchor in [&inactive, &resolved] {
            let empty = inbox.poll(Some(anchor), 1);
            assert!(empty.messages.is_empty() && !empty.has_more);
        }
        assert_eq!(
            inbox
                .call(
                    "agent.message.claim",
                    json!({"repository_id":REPO,"message_id":inactive})
                )
                .unwrap_err()
                .code,
            ErrorCode::ConfigurationConflict
        );
        assert_eq!(
            inbox.call("agent.message.ack", args).unwrap_err().code,
            ErrorCode::PermissionDenied
        );
    });
}

#[test]
fn claim_leases_observe_precise_instants_and_only_one_concurrent_reclaim_can_win() {
    with_inbox(|inbox| {
        inbox.seed(3);
        let args = |n| json!({"repository_id":REPO,"message_id":id(n)});
        for n in 1..=2 {
            inbox.call("agent.message.claim", args(n)).unwrap();
        }
        inbox.database.transaction(|tx| {
            tx.execute_batch(
                "UPDATE agent_messages SET claimed_until='2026-09-03T12:00:00.000000001Z' WHERE message_id='q0000000000000001';
                 UPDATE agent_messages SET claimed_until='2026-09-03T13:00:00+01:00' WHERE message_id='q0000000000000002';"
            )?;
            Ok(())
        }).unwrap();
        let mixed = inbox.poll(None, 3);
        assert!(mixed.messages[0].claimed_by.is_some());
        assert!(mixed.messages[1].claimed_by.is_none());
        assert!(mixed.messages[2].claimed_by.is_none());
        assert_eq!(
            inbox.call("agent.message.claim", args(1)).unwrap_err().code,
            ErrorCode::ConfigurationConflict
        );
        inbox.call("agent.message.ack", args(1)).unwrap();
        assert_eq!(
            inbox.call("agent.message.ack", args(2)).unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        let race = |operation| {
            let start = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                let invoke = || {
                    start.wait();
                    inbox.call(operation, args(2))
                };
                let contender = scope.spawn(invoke);
                let current = invoke();
                let other = contender.join().unwrap();
                assert_ne!(current.is_ok(), other.is_ok());
                current.err().or_else(|| other.err()).unwrap().code
            })
        };
        // A winning mutation must return its own row even under read-pool
        // contention, without a second lookup after committing the change.
        let held = crate::request_responsiveness_tests::HeldLane::new(
            inbox.database.clone(),
            crate::database::Lane::Read,
        );
        assert_eq!(
            race("agent.message.claim"),
            ErrorCode::ConfigurationConflict
        );
        assert_eq!(race("agent.message.ack"), ErrorCode::PermissionDenied);
        drop(held);
        assert_eq!(inbox.poll(Some(&id(2)), 1).messages[0].message_id, id(3));
    });
}

#[test]
fn mcp_alias_and_call_operation_use_the_same_exclusive_cursor() {
    use rmcp::ServiceExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    with_inbox(|inbox| {
        inbox.seed(1);
        let reminder = inbox.reminder("mcp");
        let adapter = crate::mcp::McpAdapter::new(&inbox.socket);
        let session = async {
            let (client, server) = tokio::io::duplex(8192);
            let runner = tokio::spawn(async move {
                adapter
                    .serve(server)
                    .await
                    .unwrap()
                    .waiting()
                    .await
                    .unwrap()
            });
            let (input, mut output) = tokio::io::split(client);
            let mut lines = tokio::io::BufReader::new(input).lines();
            let initialize = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion":"2024-11-05","capabilities":{},
                "clientInfo":{"name":"inbox-fixture","version":"1"}
            }});
            output
                .write_all(format!("{initialize}\n").as_bytes())
                .await
                .unwrap();
            let initialized: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert!(initialized.get("error").is_none());
            let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
            output
                .write_all(format!("{ready}\n").as_bytes())
                .await
                .unwrap();
            let mut call = async |request_id: u32, name: &str, arguments: Value| {
                let request = json!({"jsonrpc":"2.0","id":request_id,"method":"tools/call",
                    "params":{"name":name,"arguments":arguments}});
                output
                    .write_all(format!("{request}\n").as_bytes())
                    .await
                    .unwrap();
                let mut reply: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(reply["id"], request_id);
                assert!(reply.get("error").is_none());
                assert_ne!(reply["result"]["isError"], true);
                reply["result"].take()
            };
            let params = json!({"repository_id":REPO,"after_id":id(1),"limit":1});
            let alias = call(2, "agent_message_poll", params.clone()).await;
            let generic = call(
                3,
                "call_operation",
                json!({
                    "operation":"agent.message.poll","params":params
                }),
            )
            .await;
            let page = &alias["structuredContent"];
            assert_eq!(page, &generic["structuredContent"]);
            assert_eq!(page["messages"][0]["message_id"], reminder);
            assert_eq!(page["has_more"], false);
            // The ordinary tool result retains its type. Review messages
            // arrive as a separate content block, outside the Plan object.
            let overview = call(
                4,
                "call_operation",
                json!({
                    "operation":"plan.overview","params":{"repository_id":REPO}
                }),
            )
            .await;
            assert!(
                overview["structuredContent"]
                    .get("_agent_messages")
                    .is_none()
            );
            let notices: Value =
                serde_json::from_str(overview["content"][1]["text"].as_str().unwrap()).unwrap();
            assert_eq!(notices[0]["message_id"], reminder);
            output.shutdown().await.unwrap();
            runner.await.unwrap();
        };
        inbox.runtime.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(10), session)
                .await
                .unwrap()
        });
    });
}
