//! One resumable step per job. A collected result is a separate transaction
//! from release: only a later call with the origin's persisted digest may Ack.
mod files;
mod rpc;
#[cfg(test)]
mod tests;

use super::Destination;
use base64::{Engine, engine::general_purpose::STANDARD};
use devcoordinator2_worker::{Health, Job, Reply, Request};
use rpc::Session;
use std::io::{self, ErrorKind, SeekFrom};
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::process::Command;

const CHUNK: usize = 1 << 20;
const STEP_CHUNKS: usize = 32;

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, reason)
}

fn pinned(dest: &Destination) -> io::Result<&str> {
    dest.worker_id.as_deref().ok_or_else(|| {
        io::Error::new(
            ErrorKind::NotConnected,
            "worker identity not yet established",
        )
    })
}

pub(super) async fn transport_call(dest: &Destination, request: Request) -> io::Result<Reply> {
    let (mut session, health) =
        Session::open(rpc::command(dest, dest.windows)?, Some(pinned(dest)?)).await?;
    if !health.transport_claims
        || (matches!(
            &request,
            Request::ReserveTicket { .. } | Request::Ticket { .. }
        ) && !health.verified_transport_return)
    {
        return Err(io::Error::new(
            ErrorKind::Unsupported,
            "worker has no transport queue",
        ));
    }
    let response = session.call(request).await?;
    session.close().await?;
    Ok(response)
}

pub(super) async fn probe(dest: &Destination, pause: Option<bool>) -> io::Result<(Health, bool)> {
    let mut windows = !dest.target.is_empty() && dest.windows;
    let open = |windows| async move {
        Session::open(rpc::command(dest, windows)?, dest.worker_id.as_deref()).await
    };
    let (mut session, mut health) = match open(windows).await {
        // Only initial discovery may try another command. Never switch after
        // a protocol or identity mismatch, or repeat a mutation on another RPC.
        Err(err)
            if !dest.target.is_empty()
                && dest.worker_id.is_none()
                && matches!(
                    err.kind(),
                    ErrorKind::UnexpectedEof | ErrorKind::BrokenPipe | ErrorKind::InvalidData
                ) =>
        {
            windows = !windows;
            open(windows).await?
        }
        result => result?,
    };
    if let Some(paused) = pause {
        health = session.pause(paused, pinned(dest)?).await?;
    }
    session.close().await?;
    Ok((health, windows))
}

pub(super) async fn advance(
    dest: &Destination,
    job: &Job,
    dir: &Path,
    commit: bool,
    verified: Option<&str>,
    release_requested: bool,
) -> io::Result<Reply> {
    step(
        rpc::command(dest, dest.windows)?,
        pinned(dest)?,
        job,
        dir,
        commit,
        verified.map(|digest| Collected {
            digest,
            release_requested,
        }),
        STEP_CHUNKS,
    )
    .await
    .map_err(|error| {
        // The parent treats InvalidInput as a permanent rejection. An OS
        // EINVAL (for example during directory sync) is never such a verdict.
        if error.kind() == ErrorKind::InvalidInput && error.raw_os_error().is_some() {
            io::Error::other("worker transfer unavailable")
        } else {
            error
        }
    })
}

struct Collected<'a> {
    digest: &'a str,
    release_requested: bool,
}

async fn step(
    command: Command,
    worker: &str,
    job: &Job,
    dir: &Path,
    commit: bool,
    verified: Option<Collected<'_>>,
    mut chunks: usize,
) -> io::Result<Reply> {
    let (mut session, health) = Session::open(command, Some(worker)).await?;
    let id = || job.id.clone();
    let mut reply = if let Some(Collected {
        digest,
        release_requested,
    }) = &verified
    {
        let digest = *digest;
        if let Some((mut file, bytes)) = files::durable_result(dir, digest, None).await? {
            // Inspect the same verified file before acknowledging even a result
            // collected by a previous coordinator. Manual release only waives
            // the output requirement, never the digest or durability checks.
            // A legacy launch failure is ambiguous even for a logs-only job.
            if !release_requested {
                file.seek(SeekFrom::Start(0)).await?;
                let file = file.into_std().await;
                let outputs = job.outputs.clone();
                let output_files = job.output_files.clone();
                let complete = tokio::task::spawn_blocking(move || {
                    devcoordinator2_worker::archive::outputs_complete(file, &outputs, &output_files)
                })
                .await
                .map_err(io::Error::other)??;
                if !complete || job.hold_for_review {
                    session.close().await?;
                    return Ok(Reply {
                        phase: if complete {
                            "review_pending"
                        } else {
                            "outputs_incomplete"
                        }
                        .into(),
                        result_sha256: digest.into(),
                        result_bytes: bytes,
                        ..Default::default()
                    });
                }
            }
            let mut receipt = session
                .call(Request::Ack {
                    id: id(),
                    sha256: digest.into(),
                })
                .await?;
            session.close().await?;
            if receipt.phase != "released" || receipt.result_sha256 != digest {
                return Err(invalid("worker release receipt mismatch"));
            }
            receipt.result_bytes = bytes;
            return Ok(receipt);
        }
        // A missing or damaged local copy cannot authorize cleanup. Recover
        // only the result that matches the already persisted identity.
        let status = session.call(Request::Status { id: id() }).await?;
        if !matches!(status.phase.as_str(), "complete" | "failed") || status.result_sha256 != digest
        {
            return Err(invalid("verified result unavailable for recovery"));
        }
        status
    } else {
        // A saved observation can age while the source is being prepared.
        // Never translate an exact file into an older recursive request.
        if !job.output_files.is_empty() && !health.exact_output_files {
            session.close().await?;
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "exact files unavailable",
            ));
        }
        // Retention is decided by the origin. Do not send an unknown field
        // to an older worker for a review-only request.
        let mut wire = job.clone();
        wire.hold_for_review = false;
        session.call(Request::Begin { job: wire }).await?
    };
    if reply.phase == "uploading" {
        reply = upload(&mut session, job, dir, reply, &mut chunks).await?;
    }
    if commit && reply.phase == "reserved" {
        reply = session.call(Request::Commit { id: id() }).await?;
    }
    match reply.phase.as_str() {
        "complete" | "failed" => {
            reply = collect(&mut session, job, dir, reply, chunks, verified.is_some()).await?;
        }
        "uploading" | "waiting" | "running" | "reserved"
            if reply.result_sha256.is_empty()
                && reply.result_bytes == 0
                && reply.exit_code.is_none() => {}
        _ => return Err(invalid("unexpected worker job phase")),
    }
    session.close().await?;
    Ok(reply)
}

async fn upload(
    session: &mut Session,
    job: &Job,
    dir: &Path,
    mut reply: Reply,
    chunks: &mut usize,
) -> io::Result<Reply> {
    if reply.offset > job.source_bytes {
        return Err(invalid("worker source offset out of range"));
    }
    if reply.offset < job.source_bytes {
        let mut source = files::open(&dir.join("source.tar.gz"), false).await?;
        if source.metadata().await?.len() != job.source_bytes {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "source snapshot size changed",
            ));
        }
        source.seek(SeekFrom::Start(reply.offset)).await?;
        let mut bytes = vec![0; CHUNK];
        while reply.offset < job.source_bytes && *chunks > 0 {
            let offset = reply.offset;
            let size = (job.source_bytes - offset).min(CHUNK as u64) as usize;
            source.read_exact(&mut bytes[..size]).await?;
            reply = session
                .call(Request::Write {
                    id: job.id.clone(),
                    offset,
                    data: STANDARD.encode(&bytes[..size]),
                })
                .await?;
            if reply.phase != "uploading" || reply.offset != offset + size as u64 {
                return Err(invalid("worker source progress mismatch"));
            }
            *chunks -= 1;
        }
    }
    if reply.offset == job.source_bytes {
        reply = session.call(Request::Submit { id: job.id.clone() }).await?;
    }
    Ok(reply)
}

async fn collect(
    session: &mut Session,
    job: &Job,
    dir: &Path,
    mut result: Reply,
    chunks: usize,
    recovering: bool,
) -> io::Result<Reply> {
    let size = result.result_bytes;
    let digest = &result.result_sha256;
    if size == 0 || digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("invalid worker result metadata"));
    }
    // A previous step may have been interrupted between rename and DB commit.
    if !recovering
        && files::durable_result(dir, digest, Some(size))
            .await?
            .is_some()
    {
        result.phase = "collected".into();
        result.offset = size;
        return Ok(result);
    }
    let mut partial = files::open(&dir.join("result.partial"), true).await?;
    let mut offset = partial.metadata().await?.len();
    if offset > size {
        partial.set_len(0).await?;
        offset = 0;
    }
    partial.seek(SeekFrom::Start(offset)).await?;
    for _ in 0..chunks {
        if offset == size {
            break;
        }
        let reply = session
            .call(Request::Read {
                id: job.id.clone(),
                offset,
            })
            .await?;
        if reply.phase != result.phase
            || reply.result_sha256 != *digest
            || reply.result_bytes != size
            || reply.exit_code != result.exit_code
            || reply.offset <= offset
            || reply.offset > size
            || reply.offset - offset > CHUNK as u64
        {
            return Err(invalid("worker result progress mismatch"));
        }
        let bytes = STANDARD
            .decode(reply.data)
            .map_err(|_| invalid("invalid worker result encoding"))?;
        if bytes.len() as u64 != reply.offset - offset {
            return Err(invalid("worker result chunk size mismatch"));
        }
        partial.write_all(&bytes).await?;
        partial.flush().await?;
        offset = reply.offset;
    }
    partial.sync_all().await?;
    if offset < size {
        // Do not publish a digest or exit status before the whole file verifies.
        return Ok(Reply {
            phase: "receiving".into(),
            offset,
            ..Reply::default()
        });
    }
    files::publish(dir, partial, digest, size).await?;
    result.phase = "collected".into();
    result.offset = offset;
    Ok(result)
}
