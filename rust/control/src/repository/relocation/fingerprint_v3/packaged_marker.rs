//! Some wheels ship a submodule's .git file alongside its packaged source.
//! It can move as data when the recorded bytes match and it points to missing
//! metadata inside this same checkout. This classification is only for rename.
use super::*;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use std::path::Component;

fn resolution() -> unix::ResolveFlags {
    unix::ResolveFlags::BENEATH | unix::ResolveFlags::NO_SYMLINKS | unix::ResolveFlags::NO_XDEV
}

pub(super) fn verified(
    directory: &File,
    before: &Stat,
    tree: &Tree<'_>,
    child: &Path,
    budget: &mut Budget,
) -> Result<bool, ProtocolError> {
    if FileType::from_raw_mode(before.st_mode) != FileType::RegularFile
        || !(1..=4096).contains(&before.st_size)
    {
        return Ok(false);
    }
    let Some(site) = child
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "site-packages"))
    else {
        return Ok(false);
    };
    let Ok(installed) = child.strip_prefix(site) else {
        return Ok(false);
    };
    let Some(installed_path) = installed.to_str() else {
        return Ok(false);
    };
    let Some((package, _)) = installed_path.split_once('/') else {
        return Ok(false);
    };
    if !package
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || installed_path.contains([',', '"', '\n', '\r'])
    {
        return Ok(false);
    }
    let mut bytes = Vec::new();
    open_file(directory, &OsString::from(".git"), before)?
        .take(4097)
        .read_to_end(&mut bytes)
        .map_err(|_| blocked("packaged Git marker is unreadable"))?;
    if bytes.len() as i64 != before.st_size {
        return Ok(false);
    }
    let Some(pointer) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| text.strip_prefix("gitdir: "))
        .map(|path| path.trim_end_matches(['\n', '\r']))
        .filter(|path| !path.is_empty() && !path.contains(['\0', '\r', '\n']))
    else {
        return Ok(false);
    };
    let parent = child
        .parent()
        .ok_or_else(|| blocked("packaged Git marker has no directory"))?;
    let root = crate::storage::fs::open_directory(tree.physical_root)?;
    if !missing_internal_target(&root, parent, Path::new(pointer)) {
        return Ok(false);
    }
    matches_wheel_record(&root, site, package, installed_path, &bytes, budget)
}

fn missing_internal_target(root: &File, parent: &Path, target: &Path) -> bool {
    let mut depth = parent.components().count();
    for part in target.components() {
        match part {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir if depth > 0 => depth -= 1,
            _ => return false,
        }
    }
    matches!(
        unix::openat2(
            root,
            parent.join(target),
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            resolution()
        ),
        Err(rustix::io::Errno::NOENT)
    )
}

fn matches_wheel_record(
    root: &File,
    site: &Path,
    package: &str,
    installed_path: &str,
    bytes: &[u8],
    budget: &mut Budget,
) -> Result<bool, ProtocolError> {
    let site = File::from(
        unix::openat2(
            root,
            site,
            OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
            resolution(),
        )
        .map_err(|_| blocked("installed package directory changed"))?,
    );
    let prefix = format!("{}-", package.to_ascii_lowercase());
    let mut candidates = names(&site, budget)?.into_iter().filter(|entry| {
        entry.to_str().is_some_and(|n| {
            n.to_ascii_lowercase().starts_with(&prefix) && n.ends_with(".dist-info")
        })
    });
    let Some(distribution) = candidates.next() else {
        return Ok(false);
    };
    if candidates.next().is_some() {
        return Ok(false);
    }
    let record = PathBuf::from(distribution).join("RECORD");
    let Ok(fd) = unix::openat2(
        &site,
        record,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
        resolution(),
    ) else {
        return Ok(false);
    };
    let mut record = File::from(fd);
    let info = unix::fstat(&record).map_err(|_| blocked("installed package record changed"))?;
    const MAX_RECORD: u64 = 8 * 1024 * 1024;
    if FileType::from_raw_mode(info.st_mode) != FileType::RegularFile
        || !(1..=MAX_RECORD as i64).contains(&info.st_size)
    {
        return Ok(false);
    }
    let mut content = Vec::new();
    (&mut record)
        .take(MAX_RECORD + 1)
        .read_to_end(&mut content)
        .map_err(|_| blocked("installed package record is unreadable"))?;
    let after = unix::fstat(&record).map_err(|_| blocked("installed package record changed"))?;
    if !same_snapshot(&info, &after) || content.len() as i64 != info.st_size {
        return Err(blocked(
            "installed package record changed during relocation review",
        ));
    }
    let expected = format!(
        "{installed_path},sha256={},{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(bytes)),
        bytes.len()
    );
    let path_field = format!("{installed_path},");
    let mut entries = content
        .split(|b| *b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| line.starts_with(path_field.as_bytes()));
    Ok(entries.next() == Some(expected.as_bytes()) && entries.next().is_none())
}
