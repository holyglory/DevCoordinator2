//! Private evidence for the installation agent. Attribution is not a return
//! address. Only the original conversation and room bindings authorize relays.
use super::*;
use crate::access::Caller;
use crate::database::{Connection, params};
use devcoordinator2_api::work_context::WorkAttribution;

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.:".contains(&c))
}

pub(crate) fn source_for_caller(caller: &Caller) -> Value {
    if caller.is_console() {
        return Value::Null;
    }
    let provider = json!(caller.client_kind);
    attribution(
        provider.as_str().unwrap_or("other"),
        caller.work.as_ref(),
        caller.client_session.as_deref(),
    )
}

pub(crate) fn attribution(
    provider: &str,
    work: Option<&WorkAttribution>,
    session: Option<&str>,
) -> Value {
    if work.is_some_and(|w| w.diagnostic.is_some()) {
        return Value::Null;
    }
    let context = work.and_then(|w| w.context.as_ref());
    let Some(thread) = context
        .map(|c| c.thread_id.as_str())
        .or(session)
        .filter(|s| identifier(s))
    else {
        return Value::Null;
    };
    if session.is_some_and(|s| s != thread)
        || !matches!(
            provider,
            "codex" | "claude" | "antigravity" | "cursor" | "other"
        )
    {
        return Value::Null;
    }
    if context.is_none() && !(provider == "codex" && crate::sketch_wake::valid_codex_thread(thread))
    {
        return Value::Null;
    }
    let mut origin = json!({"provider":provider,"thread_id":thread});
    if let Some(c) = context {
        for (key, value) in [
            ("native_project_id", Some(c.native_project_id.as_str())),
            ("workstream_id", c.workstream_id.as_deref()),
            ("outcome_id", c.outcome_id.as_deref()),
        ] {
            if let Some(v) = value.filter(|s| identifier(s)) {
                origin[key] = json!(v)
            }
        }
    }
    origin
}

// Labels are for display only. Preserve every matching membership rather than
// silently picking a project by label. The checkout must belong to this source.
pub(super) fn repository(
    db: &Connection,
    repo: &str,
    tree: Option<&str>,
) -> Result<Value, DatabaseError> {
    let name = db
        .query_row(
            "SELECT display_name FROM repositories WHERE repository_id=$1",
            [repo],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let mut rows=db.prepare(
        "SELECT p.project_id,p.name,s.repository_id,s.name,c.branch_name,c.head,
          COALESCE(c.task_id,b.task_id),COALESCE(c.owner,b.owner)
         FROM project_repository_memberships m JOIN projects p USING(project_id)
         JOIN project_sources s ON s.repository_id=m.repository_id AND s.project_id=m.project_id
         LEFT JOIN project_checkouts c ON c.project_id=m.project_id AND c.repository_id=m.repository_id
            AND c.physical_repository_id=m.physical_repository_id AND c.worktree_id=$2
         LEFT JOIN project_branches b ON b.project_id=c.project_id AND b.branch_id=c.branch_id AND b.repository_id=c.repository_id
         WHERE m.physical_repository_id=$1 ORDER BY p.project_id LIMIT 17")?;
    let mut projects=rows.query_map(params![repo,tree],|r|{
        let field=|i|r.get::<_,Option<String>>(i);
        Ok(json!({"project_id":field(0)?,"name":field(1)?,"source_repository_id":field(2)?,
            "source_name":field(3)?,"branch":field(4)?,"head":field(5)?,"task_id":field(6)?,
            "owner_label":field(7)?.filter(|s|s.len()<=128 && !s.contains(['@','/','\\']) && !s.chars().any(char::is_control))}))
    })?.collect::<Result<Vec<_>,_>>()?;
    let more = projects.len() > 16;
    projects.truncate(16);
    Ok(
        json!({"repository_id":repo,"repository_name":name,"worktree_id":tree,"projects":projects,"more_projects":more}),
    )
}

impl TelegramService {
    pub(super) fn context_for_event(&self, event: &TelegramEvent) -> Result<Value, ProtocolError> {
        let id = |name: &str| {
            event
                .fields
                .get(name)
                .and_then(Value::as_str)
                .filter(|v| identifier(v))
        };
        let subject = event.fields.get("subject_id").and_then(Value::as_str);
        let kind = id("subject_kind");
        let deploy = id("deployment_id").or_else(|| match kind? {
            "deployment" => id("subject_id"),
            "component" => subject?
                .split_once('/')
                .map(|v| v.0)
                .filter(|v| identifier(v)),
            _ => None,
        });
        self.inner.database.read(|db|{
            let mut repo=id("repository_id").or_else(||(kind==Some("repository")).then(||id("subject_id")).flatten()).map(str::to_owned);
            let mut tree=id("worktree_id").map(str::to_owned);
            if let Some(deployment)=deploy && let Some((r,w))=db.query_row(
                "SELECT repository_id,worktree_id FROM deployments WHERE deployment_id=$1
                 UNION ALL SELECT repository_id,NULL FROM observed_deployments WHERE observed_deployment_id=$1 LIMIT 1",
                [deployment],|row|Ok((row.get::<_,String>(0)?,row.get::<_,Option<String>>(1)?))).optional()?
                && repo.as_ref().is_none_or(|v|v==&r) {
                repo=Some(r);
                tree=tree.or(w);
            }
            let mut context=match repo {Some(r)=>repository(db,&r,tree.as_deref())?,None=>json!({"scope":"server"})};
            context["responsible_chat"]=event.fields.get("requester").cloned().unwrap_or_default();
            if let Some(v)=deploy{context["deployment_id"]=json!(v)}
            for key in ["release_id","bug_id","alert_kind","subject_kind","severity","component"]{
                if let Some(v)=id(key){context[key]=json!(v)}
            }
            if event.kind.starts_with("bug.") && let Some(v)=id("run_id"){context["run_id"]=json!(v)}
            Ok(context)
        }).map_err(database_error)
    }

    pub(super) fn hub_room_name(&self, id: &str) -> Result<Option<String>, ProtocolError> {
        self.inner.database.read(|db|Ok(db.query_row(
            "SELECT r.name FROM agent_hub_rooms r JOIN agent_hub_room_members m USING(room_id)
             JOIN agent_hub_agents a ON a.agent_id=m.agent_id WHERE r.room_id=$1 AND r.space='private'
             AND r.archived_at IS NULL AND a.space='private' AND a.token_hash='local-runtime'
             AND a.handle='devcoordinator-telegram-agent' AND a.state='active'",
            [id],|r|r.get(0)).optional()?)).map_err(database_error)
    }

    // The active key keeps this item off the busy list. Consume the observer
    // copy only after the provider has successfully reviewed the message.
    pub(crate) fn claim_repository(
        &self,
        revision: u32,
    ) -> Result<Option<(String, Value)>, ProtocolError> {
        let now = timestamp(self.inner.clock.now_utc())?;
        self.inner.database.transaction(|tx|{
            let Some(message)=repository_mail(tx,0,1)?.pop() else{return Ok(None)};
            let id=message["id"].as_i64().ok_or_else(inbox::changed)?;
            let key=format!("repository-{id}");
            if tx.execute("UPDATE agent_runtime_session SET status='running',active_request_id=$1,last_error=NULL,updated_at=$2
                WHERE singleton=1 AND active_request_id IS NULL AND EXISTS (SELECT 1 FROM agent_runtime_settings WHERE enabled AND revision=$3)",
                params![key,now,revision])?!=1{return Ok(None)}
            Ok(Some((key,message)))
        }).map_err(database_error)
    }
}

pub(super) fn repository_mail(
    tx: &Transaction<'_>,
    after: i64,
    limit: i64,
) -> Result<Vec<Value>, DatabaseError> {
    let mut query=tx.prepare("SELECT i.seq,m.message_id,m.repository_id,m.kind,m.subject_id,m.summary,m.created_at,
           c.thread_id,p.owner_thread_id,s.batch_id,i.activation_id,
           (SELECT jsonb_agg(DISTINCT jsonb_build_object('provider','codex','thread_id',sc.thread_id,'batch_id',sk.batch_id))
            FROM sketch_surface_activations sa CROSS JOIN LATERAL jsonb_array_elements_text(sa.sketch_ids_json) choice(id)
            JOIN sketches sk ON sk.sketch_id=choice.id AND sk.repository_id=sa.repository_id
            JOIN sketch_conversations sc ON sc.batch_id=sk.batch_id
            WHERE sa.activation_id=i.activation_id AND sa.repository_id=m.repository_id AND sa.surface_id=m.subject_id),i.interrupted
         FROM telegram_repository_inbox i JOIN agent_messages m USING(message_id)
         LEFT JOIN sketches s ON m.kind LIKE 'sketch.%' AND s.sketch_id=m.subject_id AND s.repository_id=m.repository_id
         LEFT JOIN sketch_conversations c ON c.batch_id=s.batch_id
         LEFT JOIN review_reminders r ON r.message_id=m.message_id AND r.repository_id=m.repository_id
         LEFT JOIN review_policies p ON p.repository_id=r.repository_id AND p.workstream_key=r.workstream_key
         WHERE i.seq>$1 AND NOT EXISTS (SELECT 1 FROM agent_runtime_session WHERE singleton=1 AND active_request_id='repository-'||i.seq)
            AND (r.message_id IS NULL OR (r.resolved=0 AND p.active=1))
            ORDER BY i.seq LIMIT $2")?;
    let rows = query
        .query_map(params![after, limit], |r| {
            let field = |i| r.get::<_, String>(i);
            let sketch: Option<String> = r.get(7)?;
            let owner: Option<String> = r.get(8)?;
            let publishers:Value=r.get::<_,Option<Value>>(11)?.unwrap_or_else(||json!([]));
            let thread = sketch
                .filter(|s| identifier(s))
                .map(|s| json!({"provider":"codex","thread_id":s}))
                .or_else(||publishers.as_array().filter(|v|v.len()==1).map(|v|v[0].clone()))
                .or_else(|| {
                    owner
                        .filter(|s| identifier(s))
                        .map(|s| json!({"thread_id":s}))
                });
            Ok((
                field(2)?,
                thread,
                json!({"id":r.get::<_,i64>(0)?,"message_id":field(1)?,
            "kind":field(3)?,"subject_id":field(4)?,"summary":field(5)?,"created_at":field(6)?,
            "batch_id":r.get::<_,Option<String>>(9)?,"activation_id":r.get::<_,Option<String>>(10)?,"publishers":publishers,"retry_review":r.get::<_,bool>(12)?}),
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(repo, chat, mut message)| {
            let mut context = repository(tx, &repo, None)?;
            context["responsible_chat"] = chat.unwrap_or_default();
            message["context"] = context;
            Ok(message)
        })
        .collect()
}
