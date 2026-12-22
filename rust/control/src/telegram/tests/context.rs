use super::super::context::source_for_caller;
use super::*;
use crate::access::Caller;
use crate::agent_hub::AgentHubService;
use crate::persistent_agent::PersistentAgentService;
use devcoordinator2_api::{ClientContext, ClientKind};

fn requester(id: &str) -> Value {
    let caller=Caller::from_client(1,1000,1000,ClientContext{
        kind:ClientKind::Codex,
        session:Some(id.into()),
        work:Some(serde_json::from_value(json!({"version":1,"native_project_id":"proj",
            "thread_id":id,"workstream_id":"build","outcome_id":"goal","experiment_ref":"excluded"})).unwrap()),
        ..Default::default()
    },None).unwrap();
    source_for_caller(&caller)
}

#[test]
fn separate_chats_and_active_project_mail_survive_grouping_and_restart() {
    let world = World::new();
    let state = PersistentAgentService::new(world.database.clone()).unwrap();
    let hub = AgentHubService::new(world.database.clone()).unwrap();
    let settings = state.settings().unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    world.link_admin(77);
    alerts::subscribe_project(&world);
    world.database.transaction(|tx|{
        tx.execute_batch("INSERT INTO projects(project_id,name,slug,created_at,updated_at,updated_by)
            VALUES('proj','Demo','demo','t','t','fixture');
            INSERT INTO projects(project_id,name,slug,created_at,updated_at,updated_by)
            VALUES('other','Demo!','other','t','t','fixture');
            INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at)
            VALUES('r2','/unrelated','Test controls','t',1000,'t');
            INSERT INTO project_sources(project_id,repository_id,name) VALUES('other','r2','Control source'),('proj','r1','Control source');
            INSERT INTO project_repository_memberships VALUES('other','r2','r2');
            INSERT INTO project_repository_memberships VALUES('proj','r1','r1');
            INSERT INTO project_checkouts(project_id,worktree_id,repository_id,physical_repository_id,absolute_path,role,
                branch_name,head,owner,task_id,record_json,updated_at,updated_by)
            VALUES ('proj','wt1','r1','r1','/never-forward','worktree','feature','headdigest','Team','task','{}','t','fixture');
            INSERT INTO agent_messages(message_id,repository_id,kind,subject_id,summary,created_at)
            SELECT 'note-'||n,'r1','sketch.annotation','s'||n,'Review this note','t' FROM generate_series(1,10)n;
            UPDATE agent_messages SET claimed_by='project-owner' WHERE message_id='note-1'")?;
        Ok(())
    }).unwrap();
    for (n, id) in ["thread-a", "thread-b", "thread-a"].into_iter().enumerate() {
        let databases = if n == 0 {
            vec![crate::test_databases::DatabaseIncident::new(
                "browser".into(),
                crate::repository_config::PostgresStorage::Disk,
            )]
        } else {
            vec![]
        };
        let event = alerts::development_with_databases("browser", n, databases)
            .with("requester", requester(id));
        world.service.enqueue_event(&event).unwrap();
    }
    assert!(
        world
            .service
            .claim_hub(settings.revision, "hub-busy")
            .unwrap()
    );
    let mut turn = inbox::Turn::new(&world.service, &hub, &settings, "hub-busy".into(), None);
    let mut call = |value| rt.block_on(turn.handle(value));
    assert!(call(json!({"op":"repository","id":9})).is_err());
    let page = call(json!({})).unwrap();
    assert_eq!(page["repository"].as_array().unwrap().len(), 8);
    assert_eq!(
        page["repository"][0]["context"]["projects"][0]["name"],
        "Demo"
    );
    assert!(page["repository"][0]["context"]["responsible_chat"].is_null());
    let next = call(json!({"op":"list","after_repository":page["after_repository"]})).unwrap();
    assert_eq!(next["repository"].as_array().unwrap().len(), 2);
    assert!(next["after_repository"].is_null());
    let first = page["repository"][0]["id"].clone();
    assert_eq!(
        call(json!({"op":"repository","id":first})).unwrap()["read"],
        true
    );
    assert!(call(json!({"op":"repository","id":first})).is_err());
    assert_eq!(page["diagnostics"].as_array().unwrap().len(), 2);
    let facts = &page["diagnostics"][0]["facts"];
    assert_eq!(facts["count"], 2);
    assert_eq!(facts["runs"][0]["remote_checks"][0]["logical_host"], 2);
    assert_eq!(facts["runs"][0]["remote_checks"][0]["role"], "execute");
    assert_eq!(facts["runs"][0]["database_incidents"][0]["storage"], "disk");
    assert!(facts["runs"][1].get("database_incidents").is_none());
    assert!(
        page["diagnostics"][1]["facts"]["runs"][0]
            .get("database_incidents")
            .is_none()
    );
    assert_eq!(facts["context"]["projects"].as_array().unwrap().len(), 1);
    assert!(!page.to_string().contains("Demo!"));
    assert_eq!(facts["runs"][1]["run_id"], "run-2");
    let context = &facts["context"];
    assert_eq!(context["repository_id"], "r1");
    assert_eq!(context["worktree_id"], "wt1");
    assert_eq!(context["projects"][0]["task_id"], "task");
    assert_eq!(context["projects"][0]["branch"], "feature");
    assert_eq!(context["responsible_chat"]["thread_id"], "thread-a");
    assert_eq!(context["responsible_chat"]["outcome_id"], "goal");
    assert_eq!(
        page["diagnostics"][1]["facts"]["context"]["responsible_chat"]["thread_id"],
        "thread-b"
    );
    assert!(!page.to_string().contains("never-forward"));
    assert!(!page.to_string().contains("excluded"));
    world
        .service
        .finish_turn(Some("same-session"), None)
        .unwrap();
    let (_, mail) = world
        .service
        .claim_repository(settings.revision)
        .unwrap()
        .unwrap();
    assert_eq!(mail["message_id"], "note-2");
    assert_eq!(mail["context"]["projects"][0]["name"], "Demo");
    assert!(call(json!({})).is_err());
    let remaining = world
        .database
        .read(|db| {
            Ok(db.query_row(
                "SELECT count(*) FROM agent_messages
        WHERE acknowledged_at IS NULL AND (message_id!='note-1' OR claimed_by='project-owner')",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .unwrap();
    assert_eq!(remaining, 10);
    world
        .service
        .finish_turn(None, Some("interrupted"))
        .unwrap();
    let (_, retry) = world
        .service
        .claim_repository(settings.revision)
        .unwrap()
        .unwrap();
    assert_eq!(retry["message_id"], "note-2");
    assert_eq!(retry["retry_review"], true);
    world.service.finish_turn(None, None).unwrap();
    world.clock.advance(46);
    let (_, _, body) = world.service.next_notification().unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), *facts);
}

#[test]
fn chat_labels_and_conflicted_sessions_never_become_responsible_threads() {
    use super::super::context::attribution;
    use devcoordinator2_api::work_context::{WorkAttribution, WorkDiagnostic, WorkSource};
    let thread = "11111111-2222-7333-8444-555555555555";
    assert!(attribution("codex", None, Some("Team")).is_null());
    assert_eq!(
        attribution("codex", None, Some(thread))["thread_id"],
        thread
    );
    let work = WorkAttribution {
        source: WorkSource::Environment,
        context: None,
        diagnostic: Some(WorkDiagnostic::SessionConflict),
    };
    assert!(attribution("codex", Some(&work), Some(thread)).is_null());
}
