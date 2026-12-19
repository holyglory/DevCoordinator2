//! The origin owns a private directory per job. Only a verified archive may
//! appear under the name used by result readers.
use super::invalid;
use sha2::{Digest, Sha256};
use std::io::{self, ErrorKind, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use tokio::fs::{self, File, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

pub(super) async fn open(path: &Path, writable: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(writable)
        .create(writable)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .await?;
    let metadata = file.metadata().await?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(invalid("unexpected job archive type"));
    }
    Ok(file)
}

async fn matches(file: &mut File, digest: &str, size: u64) -> io::Result<bool> {
    file.seek(SeekFrom::Start(0)).await?;
    let mut sha = Sha256::new();
    let mut block = vec![0; 128 * 1024];
    let mut total = 0;
    loop {
        let n = file.read(&mut block).await?;
        if n == 0 {
            break;
        }
        total += n as u64;
        sha.update(&block[..n]);
    }
    let hex: String = sha.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(total == size && hex.eq_ignore_ascii_case(digest))
}

async fn sync_directory(dir: &Path) -> io::Result<()> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
        .await?
        .sync_all()
        .await
}

pub(super) async fn durable_result(
    dir: &Path,
    digest: &str,
    size: Option<u64>,
) -> io::Result<Option<(File, u64)>> {
    let mut file = match open(&dir.join("result.tar.gz"), false).await {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let bytes = file.metadata().await?.len();
    if bytes == 0
        || size.is_some_and(|expected| bytes != expected)
        || !matches(&mut file, digest, bytes).await?
    {
        return Ok(None);
    }
    // A previous directory sync may have failed after the rename succeeded.
    file.sync_all().await?;
    sync_directory(dir).await?;
    Ok(Some((file, bytes)))
}

pub(super) async fn publish(dir: &Path, mut file: File, digest: &str, size: u64) -> io::Result<()> {
    if !matches(&mut file, digest, size).await? {
        // The worker still owns the original. Restart only the damaged draft.
        file.set_len(0).await?;
        file.sync_all().await?;
        return Err(invalid("result checksum mismatch"));
    }
    fs::rename(dir.join("result.partial"), dir.join("result.tar.gz")).await?;
    sync_directory(dir).await
}
