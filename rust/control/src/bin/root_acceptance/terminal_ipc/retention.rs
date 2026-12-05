//! Real expiry proof negatives extend the existing terminal IPC journey.
use super::*;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;

fn refused_operation(world: &World, operation: &str, request: &Value) -> Result<(), String> {
    let response = world.call(operation, request.clone())?;
    ensure!(
        response["ok"] == false
            && matches!(
                response["error"]["code"].as_str(),
                Some("storage_unavailable" | "configuration_conflict" | "storage_blocked")
            ),
        "retained run guard was not enforced: {}",
        bounded_json(&response)
    );
    Ok(())
}

fn remove_owned_reappearance_directories(created: &[PathBuf]) -> Result<(), String> {
    for path in created {
        match fs::remove_dir(path) {
            Ok(()) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => {}
            Err(error) => return Err(error.to_string()),
        }
        // The private daemon may observe our deliberately malformed new log
        // container during the refusal and create its empty maintenance lock.
        // This is not an original run file: only clean this exact newly made
        // fixture directory, with one root-owned zero-byte unlocked file.
        ensure!(
            path.file_name().is_some_and(|v| v == "logs"),
            "unrecognized fixture reappearance contents"
        );
        let entries = fs::read_dir(path)
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        ensure!(
            entries.len() == 1 && entries[0].file_name() == "maintenance.lock",
            "unexpected data in fixture-created log container"
        );
        let lock = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path.join("maintenance.lock"))
            .map_err(|e| e.to_string())?;
        let metadata = lock.metadata().map_err(|e| e.to_string())?;
        ensure!(
            metadata.is_file()
                && metadata.len() == 0
                && metadata.nlink() == 1
                && metadata.uid() == 0,
            "fixture maintenance lock ownership changed"
        );
        wait_for_value(
            "private fixture maintenance lease release",
            Duration::from_secs(30),
            || {
                if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                    return Ok(Some(json!(true)));
                }
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
                    Ok(None)
                } else {
                    Err(error.to_string())
                }
            },
        )?;
        let named =
            fs::symlink_metadata(path.join("maintenance.lock")).map_err(|e| e.to_string())?;
        ensure!(
            (named.dev(), named.ino(), named.mode(), named.len())
                == (metadata.dev(), metadata.ino(), metadata.mode(), 0),
            "fixture maintenance lock replaced"
        );
        fs::remove_file(path.join("maintenance.lock")).map_err(|e| e.to_string())?;
        fs::remove_dir(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(super) fn before_prepare(
    world: &mut World,
    request: &Value,
    run: &Path,
    endpoints: &[PathBuf],
) -> Result<(), String> {
    let job: Value = serde_json::from_slice(
        &fs::read(world.base.join("real-terminal-log-retention-job.json"))
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let id = job["job_id"].as_str().ok_or("expiry job missing")?;
    let database = world.authority()?;
    let original: String = database
        .read(|c| {
            c.query_row(
                "SELECT job_json::text FROM storage_jobs WHERE job_id=$1",
                [id],
                |r| r.get(0),
            )
            .map_err(devcoordinator2_control::database::DatabaseError::from)
        })
        .map_err(|e| e.to_string())?;
    for field in ["kind", "state", "actor"] {
        database.transaction(|c|{c.execute("UPDATE storage_jobs SET job_json=jsonb_set(job_json,ARRAY[$2::text],to_jsonb('foreign'::text)) WHERE job_id=$1",(id,field))?;Ok(())}).map_err(|e|e.to_string())?;
        let result = refused_operation(world, "project.checkout.relocate.prepare", request);
        database
            .transaction(|c| {
                c.execute(
                    "UPDATE storage_jobs SET job_json=$2 WHERE job_id=$1",
                    (id, &original),
                )?;
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        result?;
    }
    // A matching serialized job is insufficient without its actual item row.
    let item:(i64,String,u64,String)=database.read(|c|c.query_row("SELECT rowid,artifact_id,step,receipt_json::text FROM storage_item_receipts WHERE job_id=$1",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).map_err(devcoordinator2_control::database::DatabaseError::from)).map_err(|e|e.to_string())?;
    database
        .transaction(|c| {
            c.execute("DELETE FROM storage_item_receipts WHERE job_id=$1", [id])?;
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    let result = refused_operation(world, "project.checkout.relocate.prepare", request);
    database.transaction(|c|{c.execute("INSERT INTO storage_item_receipts(rowid,job_id,artifact_id,step,receipt_json) VALUES($1,$2,$3,$4,$5)",(item.0,id,&item.1,item.2,&item.3))?;Ok(())}).map_err(|e|e.to_string())?;
    result?;
    database.transaction(|c|{c.execute("UPDATE storage_item_receipts SET receipt_json=jsonb_set(receipt_json,'{status}',to_jsonb('blocked'::text)) WHERE job_id=$1",[id])?;Ok(())}).map_err(|e|e.to_string())?;
    let result = refused_operation(world, "project.checkout.relocate.prepare", request);
    database
        .transaction(|c| {
            c.execute(
                "UPDATE storage_item_receipts SET receipt_json=$2 WHERE job_id=$1",
                (id, &item.3),
            )?;
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    result?;
    // A reappeared selected log root may never be blessed by an old receipt.
    let mut created = Vec::new();
    let mut path = run.to_owned();
    while !path.exists() {
        created.push(path.clone());
        path = path.parent().ok_or("run parent missing")?.into();
    }
    let parent_metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    for p in created.iter().rev() {
        fs::create_dir(p).map_err(|e| e.to_string())?;
    }
    let result = refused_operation(world, "project.checkout.relocate.prepare", request);
    remove_owned_reappearance_directories(&created)?;
    same_mtime(&path, &parent_metadata)?;
    result?;
    let fifo = endpoints
        .iter()
        .find(|p| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_fifo()))
        .ok_or("FIFO missing")?;
    let live = holder(world, "fifo", "", fifo)?;
    let result = refused_operation(world, "project.checkout.relocate.prepare", request);
    drop(live);
    result?;
    let pair = fifo
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or("pair filename invalid")?
        .strip_prefix("clr-debug-pipe-")
        .and_then(|v| v.strip_suffix("-in").or_else(|| v.strip_suffix("-out")))
        .ok_or("pair identity invalid")?;
    let full = world
        .repo
        .join(".devcoordinator/test/current/scratch")
        .join(format!("dotnet-diagnostic-{pair}-socket"));
    let capped = PathBuf::from(std::ffi::OsStr::from_bytes(
        &full.as_os_str().as_encoded_bytes()[..full.as_os_str().as_encoded_bytes().len().min(107)],
    ));
    if capped.is_dir() {
        let directory = if capped == world.repo.join(".devcoordinator/test/current") {
            world.repo.join(".devcoordinator/test/current")
        } else {
            let scratch = world.repo.join(".devcoordinator/test/current/scratch");
            ensure!(
                capped == scratch,
                "unexpected directory occupied the test socket name"
            );
            scratch
        };
        // A listener can survive unlinking while the original directory is put back.
        let parked = directory.with_extension("parked");
        fs::rename(&directory, &parked).map_err(|e| e.to_string())?;
        let listener = holder(world, "socket-unlinked", "private", &directory);
        fs::rename(&parked, &directory).map_err(|e| e.to_string())?;
        let listener = listener?;
        let result = refused_operation(world, "project.checkout.relocate.prepare", request);
        drop(listener);
        result?;
    } else if !endpoints.iter().any(|p| p == &capped) {
        for network in ["", "private", "detached"] {
            let listener = holder(world, "socket-unlinked", network, &capped)?;
            ensure!(
                !capped.exists(),
                "owned diagnostic listener pathname was not unlinked"
            );
            let result = refused_operation(world, "project.checkout.relocate.prepare", request);
            drop(listener);
            result?;
        }
        world
            .measurements
            .insert("missing_socket_live_listener_namespace_refusals".into(), 3);
    }
    world
        .measurements
        .insert("retained_run_prepare_refusal_classes".into(), 7);
    Ok(())
}

/// Reproduce an imported observation that still lists an actually expired
/// run. Keep the real job and item records written by the retention owner.
pub(super) fn replay_observation(
    world: &World,
    request: &Value,
    run: &Path,
) -> Result<(i64, String, u64), String> {
    let database = world.authority()?;
    let job: Value = serde_json::from_slice(
        &fs::read(world.base.join("real-terminal-log-retention-job.json"))
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let aid = job["receipts"][0]["artifact_id"]
        .as_str()
        .ok_or("original item missing")?;
    let stamp = job["completed_at_ms"]
        .as_u64()
        .ok_or("original completion missing")?;
    let rowid=database.transaction(|c|{
        c.query_row("UPDATE storage_artifacts SET removed_at_ms=NULL, record_json=jsonb_set(record_json,'{artifact,removed_at_ms}','null'::jsonb) WHERE artifact_id=$1 AND removed_at_ms=$2 RETURNING rowid",
            (aid,stamp),|r|r.get::<_,i64>(0)).map_err(devcoordinator2_control::database::DatabaseError::from)
    }).map_err(|e|e.to_string())?;
    let mut created = Vec::new();
    let mut path = run.to_owned();
    while !path.exists() {
        created.push(path.clone());
        path = path.parent().ok_or("missing run parent")?.to_owned();
    }
    let previous = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    for p in created.iter().rev() {
        fs::create_dir(p).map_err(|e| e.to_string())?;
    }
    let refused = refused_operation(world, "project.checkout.relocate.prepare", request);
    remove_owned_reappearance_directories(&created)?;
    same_mtime(&path, &previous)?;
    refused?;
    let unmarked=database.read(|c|c.query_row("SELECT removed_at_ms IS NULL FROM storage_artifacts WHERE rowid=$1 AND artifact_id=$2",(rowid,aid),|r|r.get::<_,bool>(0)).map_err(devcoordinator2_control::database::DatabaseError::from)).map_err(|e|e.to_string())?;
    ensure!(unmarked, "a reappeared run acquired a removal stamp");
    Ok((rowid, aid.to_owned(), stamp))
}

pub(super) fn assert_original_removal(
    world: &World,
    rowid: i64,
    aid: &str,
    stamp: u64,
) -> Result<(), String> {
    let database = world.authority()?;
    let restored=database.read(|c|c.query_row("SELECT removed_at_ms, (record_json#>>'{artifact,removed_at_ms}')::bigint FROM storage_artifacts WHERE rowid=$1 AND artifact_id=$2",(rowid,aid),|r|Ok((r.get::<_,u64>(0)?,r.get::<_,u64>(1)?))).map_err(devcoordinator2_control::database::DatabaseError::from)).map_err(|e|e.to_string())?;
    ensure!(
        restored == (stamp, stamp),
        "reconciliation did not retain the original retirement timestamp"
    );
    Ok(())
}

pub(super) fn after_move(
    world: &mut World,
    request: &Value,
    reference: &Value,
    target: &Path,
) -> Result<(), String> {
    let job: Value = serde_json::from_slice(
        &fs::read(world.base.join("real-terminal-log-retention-job.json"))
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let id = job["job_id"].as_str().ok_or("expiry job missing")?;
    let database = world.authority()?;
    let row: i64 = database
        .read(|c| {
            c.query_row(
                "SELECT rowid FROM storage_item_receipts WHERE job_id=$1",
                [id],
                |r| r.get(0),
            )
            .map_err(devcoordinator2_control::database::DatabaseError::from)
        })
        .map_err(|e| e.to_string())?;
    // Reinserted/same-JSON authority with a different row generation refuses
    // idempotent recovery, verification and commit before any publication.
    database
        .transaction(|c| {
            c.execute(
                "UPDATE storage_item_receipts SET rowid=rowid+1000000 WHERE job_id=$1",
                [id],
            )?;
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    let result: Result<(), String> = (|| {
        refused_operation(world, "project.checkout.relocate.prepare", request)?;
        for op in [
            "project.checkout.relocate.verify",
            "project.checkout.relocate.commit",
        ] {
            refused_operation(world, op, reference)?;
        }
        Ok(())
    })();
    database
        .transaction(|c| {
            c.execute(
                "UPDATE storage_item_receipts SET rowid=$2 WHERE job_id=$1",
                (id, row),
            )?;
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    result?;
    let summary: Value = serde_json::from_slice(
        &fs::read(target.join(".devcoordinator/test/current/summary.json"))
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let run = target
        .join(".devcoordinator/test/logs/runs")
        .join(summary["run_id"].as_str().ok_or("moved run ID missing")?);
    let mut created = Vec::new();
    let mut parent = run.clone();
    while !parent.exists() {
        created.push(parent.clone());
        parent = parent
            .parent()
            .ok_or("raw run ancestor missing")?
            .to_owned();
    }
    let before = fs::symlink_metadata(&parent).map_err(|e| e.to_string())?;
    for path in created.iter().rev() {
        fs::create_dir(path).map_err(|e| e.to_string())?;
    }
    let result: Result<(), String> = (|| {
        refused_operation(world, "project.checkout.relocate.prepare", request)?;
        for operation in [
            "project.checkout.relocate.verify",
            "project.checkout.relocate.commit",
        ] {
            refused_operation(world, operation, reference)?;
        }
        Ok(())
    })();
    remove_owned_reappearance_directories(&created)?;
    same_mtime(&parent, &before)?;
    result?;
    let scratch = target.join(".devcoordinator/test/current/scratch");
    let fifo = fs::read_dir(&scratch)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .find(|p| p.file_type().is_ok_and(|m| m.is_fifo()))
        .ok_or("moved FIFO missing")?
        .path();
    let live = holder(world, "fifo", "", &fifo)?;
    let result: Result<(), String> = (|| {
        for op in [
            "project.checkout.relocate.verify",
            "project.checkout.relocate.commit",
        ] {
            refused_operation(world, op, reference)?;
        }
        Ok(())
    })();
    drop(live);
    result?;
    let plan: Value = serde_json::from_slice(
        &fs::read(target.join(".devcoordinator/test/current/check-plan.json"))
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let original = Path::new(
        plan["worktree_root"]
            .as_str()
            .ok_or("original plan root missing")?,
    );
    let pair = fifo
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or("pair identity missing")?
        .strip_prefix("clr-debug-pipe-")
        .and_then(|v| v.strip_suffix("-in").or_else(|| v.strip_suffix("-out")))
        .ok_or("pair identity invalid")?;
    let full = original
        .join(".devcoordinator/test/current/scratch")
        .join(format!("dotnet-diagnostic-{pair}-socket"));
    let capped = Path::new(std::ffi::OsStr::from_bytes(
        &full.as_os_str().as_encoded_bytes()[..full.as_os_str().as_encoded_bytes().len().min(107)],
    ));
    let moved_socket = target.join(capped.strip_prefix(original).map_err(|e| e.to_string())?);
    if !moved_socket.exists() {
        let listener = holder(world, "socket-unlinked", "private", &moved_socket)?;
        let result: Result<(), String> = (|| {
            for operation in [
                "project.checkout.relocate.verify",
                "project.checkout.relocate.commit",
            ] {
                refused_operation(world, operation, reference)?;
            }
            Ok(())
        })();
        drop(listener);
        result?;
        world
            .measurements
            .insert("missing_socket_postmove_listener_refusals".into(), 2);
    }
    world
        .measurements
        .insert("retained_run_recovery_verify_commit_refusals".into(), 8);
    Ok(())
}
