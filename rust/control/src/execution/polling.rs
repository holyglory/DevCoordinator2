use super::*;
use std::collections::{BTreeMap, BTreeSet};
use tokio::task::JoinSet;

struct Probe {
    name: String,
    dest: Destination,
    pause: Option<bool>,
}
struct Progress {
    dest: Destination,
    job: Job,
    commit: bool,
    release_requested: bool,
    verified: Option<String>,
    attempts: u32,
}

impl Execution {
    fn targets(&self) -> Result<Vec<Probe>> {
        self.database.call(|c|{
            c.execute("INSERT INTO execution_hosts(name,target,owner_uid) SELECT 'local','',execution_uid FROM agent_runtime_settings WHERE singleton=1 AND execution_uid>1 AND NOT EXISTS (SELECT 1 FROM execution_hosts WHERE name='local') ON CONFLICT DO NOTHING",[])?;
            let mut query=c.prepare("SELECT name,target,owner_uid,windows,worker_id,pending_pause FROM execution_hosts")?;
            Ok(query.query_map([],|r|Ok(Probe{name:r.get(0)?,dest:Destination{target:r.get(1)?,uid:r.get(2)?,windows:r.get(3)?,worker_id:r.get(4)?},pause:r.get(5)?}))?.collect::<crate::database::Result<Vec<_>>>()?)
        }).map_err(db)
    }

    async fn observe(&self, p: Probe) -> Result<()> {
        let d = p.dest;
        let pause = p.pause.filter(|_| d.worker_id.is_some());
        let reply = transfer::probe(&d, pause).await;
        let (health, windows) = match reply {
            Ok((health, _)) if d.target.is_empty() && !health.coordinator => {
                self.offline(&p.name, &d, "coordinator_required")?;
                return Ok(());
            }
            Ok(pair) => pair,
            Err(e) => {
                let reason = match e.kind() {
                    io::ErrorKind::PermissionDenied => "identity_changed",
                    io::ErrorKind::Unsupported => "version_mismatch",
                    _ => "unreachable",
                };
                return self.offline(&p.name, &d, reason);
            }
        };
        let json = serde_json::to_string(&health).map_err(|_| bad("Invalid host observation."))?;
        let result=self.database.call(|c|{
            c.execute("UPDATE execution_hosts SET worker_id=$3,windows=$4,health=$5::jsonb,sampled_at=$6,problem=NULL,pending_pause=CASE WHEN pending_pause=$7 THEN NULL ELSE pending_pause END WHERE name=$1 AND target=$2 AND (worker_id IS NULL OR worker_id=$3)",params![p.name,d.target,health.worker_id,windows,json,now(),pause])?;
            Ok(())
        });
        if result.is_err() {
            return self.offline(&p.name, &d, "registration_conflict");
        }
        Ok(())
    }

    fn offline(&self, name: &str, d: &Destination, reason: &str) -> Result<()> {
        self.database.call(|c|{
            c.execute("UPDATE execution_hosts SET problem=$3 WHERE name=$1 AND target=$2 AND problem IS DISTINCT FROM $3",params![name,d.target,reason])?;
            Ok(())
        }).map_err(db)
    }

    fn jobs(&self) -> Result<Vec<Progress>> {
        self.database.read(|c|{
            let mut q=c.prepare("SELECT h.target,h.owner_uid,h.windows,h.worker_id,j.job::text,j.commit_requested,j.result_sha256,j.attempts,j.phase='release_requested' FROM execution_jobs j JOIN execution_hosts h ON j.host=h.name WHERE j.phase NOT IN ('released','rejected','outputs_incomplete','review_pending') AND j.retry_at<=$1 AND h.problem IS NULL AND h.worker_id IS NOT NULL AND h.sampled_at>=$2 ORDER BY j.retry_at,j.created_at")?;
            let rows=q.query_map(params![now(),now().saturating_sub(45)],|r|Ok((Destination{target:r.get(0)?,uid:r.get(1)?,windows:r.get(2)?,worker_id:r.get(3)?},r.get::<_,String>(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?)))?;
            let mut work=Vec::new();
            for row in rows{
                let (dest,raw,commit,verified,attempts,release_requested)=row?;
                work.push(Progress{dest,job:serde_json::from_str(&raw).map_err(|_|bad("Invalid saved execution."))?,commit,verified,attempts,release_requested});
            }
            Ok(work)
        }).map_err(db)
    }

    async fn advance(&self, p: Progress) -> Result<()> {
        let dir = self.root.join(&p.job.id);
        let reply = transfer::advance(
            &p.dest,
            &p.job,
            &dir,
            p.commit,
            p.verified.as_deref(),
            p.release_requested,
        )
        .await;
        let id = p.job.id;
        match reply {
            Ok(reply) => {
                // A missing local copy requires another transfer, possibly
                // many chunks. Keep the release decision bound to the same
                // digest through recovery, including controller restarts.
                let phase = if p.release_requested
                    && matches!(reply.phase.as_str(), "receiving" | "collected")
                {
                    "release_requested".to_owned()
                } else {
                    reply.phase
                };
                let sha = if matches!(
                    phase.as_str(),
                    "collected" | "outputs_incomplete" | "review_pending"
                ) {
                    Some(reply.result_sha256)
                } else {
                    None
                };
                let delay = if matches!(phase.as_str(), "reserved" | "running" | "waiting") {
                    3
                } else {
                    0
                };
                self.database.call(|c|{
                    c.execute("UPDATE execution_jobs SET phase=$2,exit_code=COALESCE($3,exit_code),result_sha256=COALESCE($4,result_sha256),retry_at=$5,
                        problem=CASE WHEN $2='outputs_incomplete' THEN 'output_collection_failed' ELSE NULL END WHERE id=$1",params![id,phase,reply.exit_code,sha,now()+delay])?;
                    Ok(())
                }).map_err(db)?;
                if phase == "released" {
                    // The checked result is the only copy needed at the origin.
                    let _ = fs::remove_file(dir.join("source.tar.gz"));
                }
            }
            Err(e) => {
                let retry = now() + 2u64.pow(p.attempts.min(6));
                let rejected = e.kind() == io::ErrorKind::InvalidInput && p.verified.is_none();
                let problem = match e.kind() {
                    io::ErrorKind::Unsupported if !p.job.output_files.is_empty() => {
                        "output_files_unsupported"
                    }
                    io::ErrorKind::Unsupported => "version_mismatch",
                    io::ErrorKind::InvalidData => "verification_failed",
                    io::ErrorKind::PermissionDenied => "identity_changed",
                    io::ErrorKind::InvalidInput => "request_refused",
                    _ => "transfer_interrupted",
                };
                self.database.call(|c|{
                    c.execute("UPDATE execution_jobs SET attempts=attempts+1,retry_at=$2,problem=$3,phase=CASE WHEN $4 AND phase='uploading' THEN 'rejected' ELSE phase END WHERE id=$1",params![id,retry,problem,rejected])?;
                    Ok(())
                }).map_err(db)?;
            }
        }
        Ok(())
    }

    /// Keep a slow or offline destination independent of all the others.
    /// The jobs on it already belong to its own persistent queue. Dropping
    /// these transient SSH channels at shutdown cannot interrupt a process.
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        let mut tasks = JoinSet::new();
        let mut busy = BTreeSet::new();
        let mut last = BTreeMap::new();
        let mut refresh = true;
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while !*shutdown.borrow() {
            let result = (|| -> Result<()> {
                for p in self.targets()? {
                    let key = format!("host:{}", p.name);
                    if !busy.contains(&key)
                        && (refresh || now() >= last.get(&key).copied().unwrap_or(0))
                    {
                        last.insert(
                            key.clone(),
                            now() + if p.dest.target.is_empty() { 4 } else { 12 },
                        );
                        let service = self.clone();
                        busy.insert(key.clone());
                        tasks.spawn(async move { (key, service.observe(p).await) });
                    }
                }
                for p in self.jobs()? {
                    let key = p.job.id.clone();
                    if busy.insert(key.clone()) {
                        let service = self.clone();
                        tasks.spawn(async move { (key, service.advance(p).await) });
                    }
                }
                Ok(())
            })();
            if result.is_err() {
                tracing::warn!("Execution registry read will retry");
            }
            refresh = false;
            // Drain completions together. Re-reading every pending row after
            // each individual RPC makes a busy host delay unrelated queues.
            loop {
                tokio::select! {
                    _=shutdown.changed()=>{tasks.shutdown().await;return},
                    _=self.signal.notified()=>{refresh=true;break},
                    _=tick.tick()=>break,
                    Some(done)=tasks.join_next(),if !tasks.is_empty()=>{
                        match done{
                            Ok((key,status))=>{busy.remove(&key);if status.is_err(){tracing::warn!("Execution state update will retry");}},
                            Err(_)=>{tasks.shutdown().await;busy.clear();tracing::warn!("Execution monitor recovered a failed task");}
                        }
                    }
                }
            }
        }
        tasks.shutdown().await;
    }
}
