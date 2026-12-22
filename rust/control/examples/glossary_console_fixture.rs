use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{BufRead, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use devcoordinator2_api::{ClientKind, RequestEnvelope};
use devcoordinator2_control::access::{Caller, RouteAccessSection};
use devcoordinator2_control::config::{CodexUsageSource, Config};
use devcoordinator2_control::control_plane::ControlPlane;
use devcoordinator2_control::daemon::OperationExecutor;
use devcoordinator2_control::database::{Database, DatabaseConfig};
use devcoordinator2_control::persistence::fixture::FixtureCluster;
use devcoordinator2_control::platform::HostClock;
use serde_json::json;

#[path = "fixture_support/projects.rs"]
mod projects_fixture;

const POSTGRES_OWNER: &str = "postgres-owner";
const CONNECTION_FILE: &str = "connection.json";

fn start_postgres() -> Result<(FixtureCluster, DatabaseConfig), Box<dyn std::error::Error>> {
    let cluster = FixtureCluster::start()?;
    let config = cluster.create_database("console_fixture")?;
    Ok((cluster, config))
}

fn own_postgres(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir(root)?;
    let (cluster, config) = start_postgres()?;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(root.join(CONNECTION_FILE))?;
    serde_json::to_writer(
        file,
        &json!({"schema":1,"connection":config.url,"data_directory":config.data_directory}),
    )?;
    let mut output = std::io::stdout().lock();
    writeln!(output, "ready")?;
    output.flush()?;

    // The parent closes this private pipe after its last backend exits.
    // Ticket checks stop the backend before restarting the very same database.
    for line in std::io::stdin().lock().lines() {
        if line? != "restart" {
            return Err("unknown fixture database command".into());
        }
        cluster.restart()?;
        writeln!(output, "ready")?;
        output.flush()?;
    }
    cluster.stop()?;
    Ok(())
}

// Opt in to one explicitly supplied CLI as the nonroot test user. An
// inherited capability policy would take precedence over that source.
fn codex_source() -> Result<CodexUsageSource, Box<dyn std::error::Error>> {
    let uid = rustix::process::getuid();
    if uid.is_root()
        || uid != rustix::process::geteuid()
        || std::env::var_os("DEVCOORDINATOR2_INSTANCE_ENV").as_deref()
            != Some(std::ffi::OsStr::new("/dev/null"))
        || std::env::var_os("DEVCOORDINATOR2_AGENT_CAPABILITY_SOURCES_FILE").is_some()
    {
        return Err(
            "projects-codex requires a nonroot runner with isolated instance policy".into(),
        );
    }
    let mut args = std::env::args_os().skip(3);
    let executable = PathBuf::from(args.next().ok_or("missing fixture CLI")?);
    let codex_home = PathBuf::from(args.next().ok_or("missing fixture Codex home")?);
    if args.next().is_some()
        || !executable.is_absolute()
        || !executable.is_file()
        || !codex_home.is_absolute()
        || !codex_home.is_dir()
    {
        return Err("projects-codex requires an absolute CLI and Codex home".into());
    }
    Ok(CodexUsageSource {
        uid: uid.as_raw(),
        executable,
        codex_home,
        api_socket: None,
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(
        std::env::args()
            .nth(1)
            .ok_or("an unused external fixture directory is required")?,
    );
    if std::env::args().nth(2).as_deref() == Some(POSTGRES_OWNER) {
        return own_postgres(&root);
    }
    let tickets = std::env::args().nth(2).as_deref() == Some("tickets");
    let agent_hub = std::env::args().nth(2).as_deref() == Some("agent-hub");
    let projects_native = std::env::args().nth(2).as_deref() == Some("projects-native");
    let projects_codex = std::env::args().nth(2).as_deref() == Some("projects-codex");
    let codex = projects_codex.then(codex_source).transpose()?;
    let projects =
        projects_native || projects_codex || std::env::args().nth(2).as_deref() == Some("projects");
    let _native_guard = if projects_native {
        Some(projects_fixture::NativeFixture::admit(&root)?)
    } else {
        None
    };
    let sketches = std::env::args().nth(2).as_deref() == Some("sketches");
    if !projects_native
        && (!(tickets || sketches || agent_hub) || !root.join("glossary-fixture.marker").is_file())
    {
        std::fs::create_dir(&root)?;
    }
    std::fs::write(
        root.join("glossary-fixture.marker"),
        "isolated glossary acceptance fixture",
    )?;
    // Keep ownership out of the database handles held by control-plane services.
    let retained_postgres = (sketches
        && std::env::args().nth(3).as_deref() == Some("retained-postgres"))
        || (tickets && std::env::args().nth(4).as_deref() == Some("retained-postgres"));
    let (database_config, cluster) = if retained_postgres {
        let connection = root.with_file_name(POSTGRES_OWNER).join(CONNECTION_FILE);
        (DatabaseConfig::from_file(&connection)?, None)
    } else {
        let (cluster, config) = start_postgres()?;
        (config, Some(cluster))
    };
    let database = Database::connect(&database_config)?;
    let health = std::env::args().nth(2).as_deref() == Some("health");
    database.transaction(|connection| {
        if connection.query_row("SELECT COUNT(*) FROM users", [], |row| row.get::<_, i64>(0))? > 0 { return Ok(()); }
        for (identity, name) in [("r1111111111111111", "Vocabulary project"), ("r2222222222222222", "Other project")] {
            connection.execute("INSERT INTO repositories(repository_id,root_path,display_name,registered_at,registered_by_uid,last_seen_at) VALUES($1,$2,$3,'now',1000,'now')", devcoordinator2_control::database::params![identity, format!("/fixture/{identity}"), name])?;
        }
        // A repository and a user-facing project have independent identities. These two
        // private projects also exercise project switching and restricted project lists.
        for (project, name, slug, repository) in [
            ("project-atlas", "Atlas", "atlas", "r1111111111111111"),
            ("project-beacon", "Beacon", "beacon", "r2222222222222222"),
        ] {
            connection.execute("INSERT INTO projects(project_id,name,slug,created_at,updated_at,updated_by) VALUES($1,$2,$3,'now','now','fixture')", devcoordinator2_control::database::params![project, name, slug])?;
            connection.execute("INSERT INTO project_sources(project_id,repository_id,name) VALUES($1,$2,$3)", devcoordinator2_control::database::params![project, repository, name])?;
            connection.execute("INSERT INTO project_repository_memberships(project_id,repository_id,physical_repository_id) VALUES($1,$2,$2)", devcoordinator2_control::database::params![project, repository])?;
        }
        connection.execute("INSERT INTO worktrees VALUES('w1111111111111111','r1111111111111111','/fixture/project','now','now')", [])?;
        connection.execute("INSERT INTO deployments(deployment_id,repository_id,worktree_id,name,source,spec_fingerprint,spec_json,state,created_at,created_by_uid,client,updated_at) VALUES('d1111111111111111','r1111111111111111','w1111111111111111','fixture','checkout','fixture','{}','stopped','now',1000,'other','now')", [])?;
        for (identity, email, admin) in [("u1111111111111111", "owner@example.test", 1), ("u2222222222222222", "viewer@example.test", 0)] {
            connection.execute("INSERT INTO users(user_id,email,administrator,created_at,created_by) VALUES($1,$2,$3,'now','fixture')", devcoordinator2_control::database::params![identity, email, admin])?;
        }
        connection.execute("INSERT INTO grants VALUES('u2222222222222222','d1111111111111111','viewer','now','fixture')", [])?;
        Ok(())
    })?;
    if sketches {
        use base64::Engine as _;
        use sha2::{Digest, Sha256};
        let image = base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk/x8AAusB9Y9Z4rUAAAAASUVORK5CYII=")?;
        let record = b"Historical fixture generation";
        std::fs::write(root.join("legacy.png"), &image)?;
        std::fs::write(root.join("legacy.txt"), record)?;
        let directory = root.clone();
        database.transaction(move |c| {
            c.execute("INSERT INTO sketch_batches(batch_id,repository_id,sketch_set,source_skill,generation_record_path,generation_record_size,generation_record_sha256,idempotency_key,created_at,created_by) VALUES('k0000000000000001','r1111111111111111','Legacy fixture','fixture',$1,$2,$3,'legacy-fixture','2026-09-01T00:00:00Z','fixture') ON CONFLICT DO NOTHING",devcoordinator2_control::database::params![directory.join("legacy.txt").to_string_lossy(),record.len() as i64,Sha256::digest(record).iter().map(|b|format!("{b:02x}")).collect::<String>()])?;
            c.execute("INSERT INTO sketches(sketch_id,batch_id,repository_id,title,file_path,byte_size,sha256,mime,width,height,decision,decision_revision,created_at,created_by) VALUES('s0000000000000001','k0000000000000001','r1111111111111111','Historical fixture option',$1,$2,$3,'image/png',1,1,'keep',1,'2026-09-01T00:00:00Z','fixture') ON CONFLICT DO NOTHING",devcoordinator2_control::database::params![directory.join("legacy.png").to_string_lossy(),image.len() as i64,Sha256::digest(&image).iter().map(|b|format!("{b:02x}")).collect::<String>()])?;
            c.execute("UPDATE sketches SET searchable='Historical fixture option' WHERE sketch_id='s0000000000000001'",[])?;
            Ok(())
        })?;
    }
    if health {
        database.transaction(|c| {
            c.execute("UPDATE repositories SET display_name='Mintleaf' WHERE repository_id='r1111111111111111'",[])?;
            c.execute("UPDATE deployments SET source='checkout',name='web',state='failed'",[])?;
            for (key,kind,subject_kind,subject,severity,message) in [
                ("component/d1111111111111111/web/unhealthy","component_unhealthy","component","d1111111111111111/web","critical","web exited"),
                ("host/disk","host_disk","host","host","critical","root filesystem below 10% free"),
                ("worktree/w1111111111111111/scratch","test_scratch","worktree","w1111111111111111","warning","test scratch exceeds 10 GiB"),
                ("host/cpu","host_cpu","host","host","warning","CPU above 90% for five minutes"),
            ] {
                c.execute("INSERT INTO alerts VALUES($1,$2,$3,$4,$5,$6,'2026-09-23T17:01:00Z','2026-09-23T17:14:00Z')",devcoordinator2_control::database::params![key,kind,subject_kind,subject,severity,message])?;
            }
            Ok(())
        })?;
    }
    let config = Config {
        socket_path: root.join("daemon.sock"),
        sandbox_bridge_dir: root.join("bridge"),
        state_dir: root.join("state"),
        unit_prefix: "devcoordinator2-glossary-fixture".into(),
        slice_name: "unused-fixture.slice".into(),
        client_group: "unused-fixture".into(),
        port_range: (40000, 40100),
        base_domain: if tickets {
            std::env::args()
                .nth(3)
                .unwrap_or_else(|| "example.test".into())
        } else {
            "example.test".into()
        },
        edge_uid: Some(999),
        admin_emails: Vec::new(),
        telegram_token_file: None,
        telegram_api: "https://api.telegram.org".into(),
        bugs_dir: root.join("bugs"),
        compose_env_allowlist_file: None,
        compose_env_authorizations: HashSet::new(),
        codex_usage_sources_file: None,
        codex_usage_sources: codex.into_iter().collect(),
    };
    let plane = ControlPlane::with_adapters(
        config.clone(),
        database.clone(),
        Arc::new(|_: &RouteAccessSection| Ok(())),
        Arc::new(HostClock),
    )?;
    let mut plane = if projects_native {
        let backend = Arc::new(
            devcoordinator2_control::storage::native::HostBackend::with_docker(
                config.clone(),
                database.clone(),
                Arc::new(projects_fixture::NoHostDocker),
            ),
        );
        plane.with_fixture_storage_backend(backend)
    } else {
        plane
    };
    let mut output = std::io::stdout().lock();
    let project_fixture = if projects {
        Some(projects_fixture::seed(&root, &plane, &database)?)
    } else {
        None
    };
    let native_runtime = if projects_native {
        Some(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?,
        )
    } else {
        None
    };
    let native_worker = if let Some(runtime) = &native_runtime {
        let scheduler = Arc::new(devcoordinator2_control::maintenance::Scheduler::new(
            database.clone(),
            1,
            32,
        )?);
        plane
            .storage()
            .set_maintenance_scheduler(Arc::downgrade(&scheduler));
        let storage = plane.storage().clone();
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let handle = runtime.spawn(async move {
            storage.serve(shutdown_rx).await;
        });
        Some((shutdown_tx, handle, scheduler))
    } else {
        None
    };

    let catalog_worker = if projects_codex {
        // Put the first periodic turn well outside the test. The browser's
        // real settings read must wake the ordinary capability job.
        database.transaction(|tx| {
            tx.execute_batch(
                "INSERT INTO coordinator_maintenance(job_key,due_at_ms,priority)
                 VALUES('capability-refresh',(extract(epoch FROM clock_timestamp())*1000)::bigint+3600000,0)",
            )?;
            Ok(())
        })?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let scheduler =
            devcoordinator2_control::maintenance::Scheduler::new(database.clone(), 1, 4)?;
        let runner = scheduler.clone();
        let jobs = devcoordinator2_control::maintenance::jobs::periodic(&plane)
            .into_iter()
            .filter(|j| j.job.name() == "capability-refresh")
            .collect();
        let (shutdown, rx) = tokio::sync::watch::channel(false);
        let handle = runtime.spawn(async move { runner.serve(jobs, rx).await });
        Some((runtime, scheduler, shutdown, handle))
    } else {
        None
    };

    for line in std::io::stdin().lock().lines() {
        let request: RequestEnvelope = serde_json::from_str(&line?)?;
        let public = request.client.identity.is_some();
        let caller = Caller {
            via_edge: public,
            pid: 1,
            uid: if public {
                999
            } else if projects_codex {
                rustix::process::getuid().as_raw()
            } else {
                1000
            },
            gid: if projects_codex && !public {
                rustix::process::getgid().as_raw()
            } else {
                1000
            },
            client_kind: if public {
                ClientKind::Edge
            } else {
                ClientKind::Other
            },
            model: None,
            effort: None,
            client_session: None,
            work: None,
            identity: request.client.identity,
        };
        if agent_hub && request.operation == "fixture.hub.reopen" {
            // Reconnect the real authority pool while keeping its PostgreSQL cluster running.
            let reopened = Database::connect(&database_config)?;
            plane = ControlPlane::with_adapters(
                config.clone(),
                reopened,
                Arc::new(|_: &RouteAccessSection| Ok(())),
                Arc::new(HostClock),
            )?;
            writeln!(
                output,
                "{}",
                json!({"protocol":3,"id":request.id,"ok":true,"data":{}})
            )?;
            output.flush()?;
            continue;
        }
        // A fixture-owned clock adjustment keeps the browser matrix independent
        // of the 90-second directory-presence window. It is never compiled
        // into a shipped binary.
        if agent_hub && request.operation == "fixture.hub.lease" {
            let id = request.params["agent_id"]
                .as_str()
                .ok_or("agent_id required")?
                .to_owned();
            let expired = request.params["expired"].as_bool().unwrap_or(false);
            database.transaction(move |c| {
                c.execute("UPDATE agent_hub_agents SET lease_expires_at=$1,state='active' WHERE agent_id=$2",devcoordinator2_control::database::params![if expired { "1970-01-01T00:00:00Z" } else { "2099-01-01T00:00:00Z" },id])?;
                Ok(())
            })?;
            writeln!(
                output,
                "{}",
                json!({"protocol":3,"id":request.id,"ok":true,"data":{}})
            )?;
            output.flush()?;
            continue;
        }
        if projects && request.operation == "fixture.projects.context" {
            writeln!(
                output,
                "{}",
                json!({"protocol":3,"id":request.id,"ok":true,"data":project_fixture})
            )?;
            output.flush()?;
            continue;
        }
        if projects && request.operation == "event.wait" {
            projects_fixture::advance_jobs(&plane)?;
            writeln!(
                output,
                "{}",
                json!({"protocol":3,"id":request.id,"ok":true,"data":{"cursor":0,"events":[],"heartbeat_due":["project-explorer"]}})
            )?;
            output.flush()?;
            continue;
        }
        // Fixture-only recovery/recurrence lets the rendered incident journey
        // exercise new occurrences without touching the installed daemon.
        if health && request.operation == "fixture.incident.recur" {
            database.transaction(|c| {
                c.execute("UPDATE alerts SET opened_at='2026-09-23T18:01:00Z' WHERE alert_key='host/disk'", [])?;
                Ok(())
            })?;
            writeln!(
                output,
                "{}",
                json!({"protocol":3,"id":request.id,"ok":true,"data":{}})
            )?;
            output.flush()?;
            continue;
        }
        let response = match plane.execute(&request.operation, request.params, &caller) {
            Ok(data) => json!({"protocol":3,"id":request.id,"ok":true,"data":data}),
            Err(error) => {
                json!({"protocol":3,"id":request.id,"ok":false,"error":{"code":error.code,"message":error.message,"detail":""}})
            }
        };
        writeln!(output, "{response}")?;
        output.flush()?;
    }
    if let Some((runtime, scheduler, shutdown, handle)) = catalog_worker {
        let _ = shutdown.send(true);
        runtime.block_on(handle)?;
        scheduler.shutdown_and_join();
    }
    if let (Some(runtime), Some((shutdown, handle, scheduler))) = (&native_runtime, native_worker) {
        let _ = shutdown.send(true);
        runtime.block_on(handle)?;
        scheduler.shutdown_and_join();
    }
    drop(native_runtime);
    drop(plane);
    database.close()?;
    if let Some(cluster) = cluster {
        cluster.stop()?;
    }
    Ok(())
}
