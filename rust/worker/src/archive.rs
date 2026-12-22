//! One portable regular-file format in both directions. Never call tar's
//! general-purpose unpacker: links, special files and ownership have no place
//! in a source snapshot or an exported result.
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use tar::{Archive, Builder, Header};

pub fn valid_relative(path: &str) -> bool {
    path.split('/').all(|part| {
        if part.is_empty()
            || part.ends_with(['.', ' '])
            || part.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
            || part.chars().any(char::is_control)
        {
            return false;
        }
        // Device names are reserved even with an extension or an alternate
        // spelling of the digit. Reject them on the sending side as well.
        let name = part
            .split('.')
            .next()
            .unwrap()
            .trim_end()
            .to_ascii_uppercase();
        !matches!(
            name.as_str(),
            "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$"
        ) && !name
            .strip_prefix("COM")
            .or_else(|| name.strip_prefix("LPT"))
            .is_some_and(|s| {
                matches!(
                    s,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
    })
}

fn ancestors(name: &str) -> impl Iterator<Item = &str> {
    name.match_indices('/').map(move |(i, _)| &name[..i])
}

/// A recursive declaration may cover an exact file. A regular file can
/// neither be a directory for another declaration nor be declared twice.
pub fn valid_outputs(outputs: &[String], output_files: &[String]) -> bool {
    let exact: BTreeSet<_> = output_files.iter().map(String::as_str).collect();
    exact.len() == output_files.len()
        && outputs.iter().all(|name| !exact.contains(name.as_str()))
        && outputs.iter().chain(output_files).all(|name| {
            valid_relative(name)
                && (exact.is_empty() || !ancestors(name).any(|p| exact.contains(p)))
        })
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid regular-file archive")
}

pub fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes junctions and other reparse points.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

// For reads and writes, walk from the trusted private directory. No path
// component supplied by an archive or by the task may redirect the walk.
#[cfg(unix)]
fn file_at(root: &Path, path: &str, create: Option<bool>) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
    use std::os::unix::fs::MetadataExt;
    let common = OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let directory = common | OFlags::DIRECTORY | OFlags::RDONLY;
    let mut parent = open(root, directory, Mode::empty())?;
    let mut parts = path.split('/');
    let leaf = parts.next_back().ok_or_else(invalid)?;
    for part in parts {
        if create.is_some()
            && let Err(error) = mkdirat(&parent, part, Mode::RWXU)
            && error != rustix::io::Errno::EXIST
        {
            return Err(error.into());
        }
        parent = openat(&parent, part, directory, Mode::empty())?;
    }
    let (flags, mode) = match create {
        Some(executable) => (
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
            if executable {
                Mode::RWXU
            } else {
                Mode::RUSR | Mode::WUSR
            },
        ),
        None => (OFlags::RDONLY, Mode::empty()),
    };
    let file = File::from(openat(parent, leaf, common | flags, mode)?);
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(invalid());
    }
    Ok(file)
}

#[cfg(not(unix))]
fn file_at(root: &Path, path: &str, create: Option<bool>) -> io::Result<File> {
    let mut dir = root.to_path_buf();
    let mut parts = path.split('/');
    let leaf = parts.next_back().ok_or_else(invalid)?;
    for part in parts {
        dir.push(part);
        if create.is_some()
            && let Err(error) = fs::create_dir(&dir)
            && error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(error);
        }
        let meta = dir.symlink_metadata()?;
        if is_link(&meta) || !meta.is_dir() {
            return Err(invalid());
        }
    }
    let path = dir.join(leaf);
    let mut options = File::options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options
        .read(create.is_none())
        .write(create.is_some())
        .create_new(create.is_some())
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_link(&meta) {
        return Err(invalid());
    }
    // Check the open handle, including on filesystems where a hard link
    // looks like a normal file in a directory listing.
    #[cfg(windows)]
    if winapi_util::file::information(&file)?.number_of_links() != 1 {
        return Err(invalid());
    }
    Ok(file)
}

/// Creates a fresh directory. On error the caller owns the partial directory
/// and must not run or acknowledge anything from it.
pub fn unpack(archive: &Path, destination: &Path) -> io::Result<()> {
    // Complete logs can compress extremely well. Limit result extraction
    // by actual storage, without applying the source snapshot ratio to logs.
    unpack_with_budget(archive, destination, u64::MAX)
}

pub fn unpack_source(archive: &Path, destination: &Path, disk_mb: u64) -> io::Result<()> {
    // Allow large ordinary trees and small highly compressible fixtures.
    // A caller can reserve a larger footprint for unusually dense inputs.
    let budget = archive
        .metadata()?
        .len()
        .saturating_mul(256)
        .saturating_add(64 << 20);
    unpack_with_budget(
        archive,
        destination,
        budget.max(disk_mb.saturating_mul(1 << 20)),
    )
}

fn unpack_with_budget(archive: &Path, destination: &Path, mut budget: u64) -> io::Result<()> {
    let absolute = std::path::absolute(destination)?;
    let disks = sysinfo::Disks::new_with_refreshed_list();
    if let Some(disk) = disks
        .list()
        .iter()
        .filter(|disk| absolute.starts_with(disk.mount_point()))
        .max_by_key(|disk| disk.mount_point().as_os_str().len())
    {
        let free = disk.available_space();
        budget = budget.min(free.saturating_sub((free / 10).min(256 << 20)));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(destination)?;
    }
    #[cfg(not(unix))]
    fs::create_dir(destination)?;
    visit(File::open(archive)?, |name, executable, size, entry| {
        let cost = size.saturating_add(4096);
        budget = budget
            .checked_sub(cost)
            .ok_or(io::ErrorKind::FileTooLarge)?;
        let mut output = file_at(destination, name, Some(executable))?;
        if io::copy(entry, &mut output)? != size {
            return Err(invalid());
        }
        Ok(())
    })
}

/// The worker and the receiving controller must agree on the only reports
/// that can legitimately omit recursive outputs. Exact files remain required.
pub fn confirmed_non_start(failure: Option<&str>) -> bool {
    matches!(
        failure,
        Some("reservation_expired" | "spawn_failed" | "invalid_source" | "source_too_large")
    )
}

/// Check the declared result without unpacking another copy. Older workers
/// can return a valid gzip containing only logs on output collection failure.
pub fn outputs_complete(
    file: File,
    outputs: &[String],
    output_files: &[String],
) -> io::Result<bool> {
    if !output_files.is_empty() && !valid_outputs(outputs, output_files) {
        return Ok(false);
    }
    let mut pending: BTreeSet<_> = outputs.iter().map(String::as_str).collect();
    let mut members = BTreeSet::new();
    let mut duplicate = false;
    let mut execution = None;
    let mut logs = [false; 2];
    visit(file, |name, _, size, reader| {
        match name {
            "stdout.log" if !logs[0] => logs[0] = true,
            "stderr.log" if !logs[1] => logs[1] = true,
            "result.json" if execution.is_none() && size <= 4 << 20 => {
                execution = Some(serde_json::from_reader::<_, serde_json::Value>(reader)?);
            }
            _ => {
                let path = name.strip_prefix("outputs/").ok_or_else(invalid)?;
                if !output_files.is_empty() && !members.insert(path.to_owned()) {
                    duplicate = true;
                }
                pending.remove(path);
                for parent in ancestors(path) {
                    pending.remove(parent);
                }
            }
        }
        Ok(())
    })?;
    let execution = execution.ok_or_else(invalid)?;
    if logs != [true, true] || !execution.is_object() {
        return Err(invalid());
    }
    // visit accepts only regular members. An exact job must have an
    // unambiguous file tree, regardless of member order or worker status.
    if duplicate
        || output_files.iter().any(|name| !members.contains(name))
        || members
            .iter()
            .any(|name| ancestors(name).any(|p| members.contains(p)))
    {
        return Ok(false);
    }
    let failure = execution["failure"].as_str();
    // Older launch_failed reports conflate a failed spawn with lost metadata
    // after a command ran. Even a valid archive cannot disambiguate them.
    if matches!(
        failure,
        Some("launch_failed" | "supervisor_unavailable" | "output_collection_failed")
    ) || execution
        .get("incomplete_outputs")
        .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
    {
        return Ok(false);
    }
    match execution.get("started_at") {
        Some(serde_json::Value::Null) => {
            Ok(output_files.is_empty() && confirmed_non_start(failure))
        }
        Some(time) if time.is_u64() => Ok(pending.is_empty() && !confirmed_non_start(failure)),
        _ => Ok(false),
    }
}

fn visit(
    file: File,
    mut read: impl FnMut(&str, bool, u64, &mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    let gzip = GzDecoder::new(BufReader::new(file));
    let mut tar = Archive::new(gzip);
    // The automatic extension parser buffers complete GNU/PAX metadata
    // records. Our packer uses only GNU long names. Bound them before reads.
    let mut long_name = None;
    for entry in tar.entries()?.raw(true) {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        if kind.is_gnu_longname() {
            if long_name.is_some() || entry.size() > 32768 {
                return Err(invalid());
            }
            let mut raw = Vec::new();
            entry.read_to_end(&mut raw)?;
            if raw.pop() != Some(0) {
                return Err(invalid());
            }
            long_name = Some(raw);
            continue;
        }
        let path = long_name
            .take()
            .map(std::borrow::Cow::Owned)
            .unwrap_or_else(|| entry.path_bytes());
        let name = String::from_utf8(path.into_owned()).map_err(|_| invalid())?;
        if !kind.is_file() || !valid_relative(&name) {
            return Err(invalid());
        }
        let executable = entry.header().mode()? & 0o111 != 0;
        read(&name, executable, entry.size(), &mut entry)?;
    }
    if long_name.is_some() {
        return Err(invalid());
    }
    // tar stops at its first zero block. Finish validating gzip's checksum
    // and the remaining tar padding, rejecting concatenated archives.
    let mut decoder = tar.into_inner();
    let mut padding = 0;
    let mut buf = [0; 8192];
    loop {
        let count = decoder.read(&mut buf)?;
        if count == 0 {
            break;
        }
        if buf[..count].iter().any(|b| *b != 0) {
            return Err(invalid());
        }
        padding += count;
        if padding > 65536 {
            return Err(invalid());
        }
    }
    if padding < 512 || padding % 512 != 0 || !decoder.into_inner().fill_buf()?.is_empty() {
        return Err(invalid());
    }
    Ok(())
}

/// Read a single-link regular file without following redirects under the private root.
pub fn open_file(root: &Path, path: &str) -> io::Result<File> {
    if !valid_relative(path) || is_link(&root.symlink_metadata()?) {
        return Err(invalid());
    }
    file_at(root, path, None)
}

pub fn check_file(root: &Path, path: &str) -> io::Result<()> {
    open_file(root, path).map(drop)
}

pub fn append_file<W: Write>(
    tar: &mut Builder<W>,
    root: &Path,
    path: &str,
    name: &str,
) -> io::Result<()> {
    if !valid_relative(name) {
        return Err(invalid());
    }
    let file = open_file(root, path)?;
    let meta = file.metadata()?;
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = false;
    let mut header = Header::new_gnu();
    header.set_mode(if executable { 0o700 } else { 0o600 });
    header.set_size(meta.len());
    header.set_cksum();
    let mut reader = (&file).take(meta.len());
    tar.append_data(&mut header, name, &mut reader)?;
    if reader.limit() != 0 || file.metadata()?.len() != meta.len() {
        return Err(invalid());
    }
    Ok(())
}

pub fn pack(root: &Path, files: &[String], destination: &Path) -> io::Result<()> {
    let mut options = File::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.create_new(true).write(true).open(destination)?;
    pack_to_writer(root, files, &file)?;
    file.sync_all()
}

pub fn pack_to_writer<W: Write>(root: &Path, files: &[String], writer: W) -> io::Result<()> {
    let mut tar = Builder::new(GzEncoder::new(writer, Compression::fast()));
    for path in files {
        append_file(&mut tar, root, path, path)?;
    }
    tar.into_inner()?.finish()?.flush()
}
