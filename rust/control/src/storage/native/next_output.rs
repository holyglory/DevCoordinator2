//! A standalone Next.js build records its effective distDir, including an override
//! supplied at build time. Bind that receipt to the tracked package and config
//! without evaluating repository JavaScript or following a generated symlink.
use super::{HostBackend, git_bytes};
use crate::storage::{
    blocked, db_error, fs, hash, json,
    model::{Context, Record},
};
use devcoordinator2_api::{ProtocolError, storage as api};
use rustix::fs::{Mode, OFlags, openat};
use serde_json::Value;
use std::{io::Read, path::Path};

fn invalid() -> ProtocolError {
    blocked("next_build_inputs_unverified")
}

fn read(path: &Path) -> Result<Vec<u8>, ProtocolError> {
    let dir = fs::open_directory(path.parent().ok_or_else(invalid)?)?;
    let fd = openat(
        &dir,
        path.file_name().ok_or_else(invalid)?,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(|_| invalid())?;
    let f = std::fs::File::from(fd);
    if !f.metadata().map_err(|_| invalid())?.is_file() {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    f.take(1_048_577)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() > 1_048_576 {
        return Err(invalid());
    }
    Ok(bytes)
}

pub(super) fn has_manifest(output: &Path) -> bool {
    output
        .join("required-server-files.json")
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file())
}

pub(super) fn output_directory(path: &Path, kind: api::Kind) -> Option<&Path> {
    match kind {
        api::Kind::BuildOutput => Some(path),
        api::Kind::DependencyCache if path.ends_with("standalone/node_modules") => {
            path.parent()?.parent()
        }
        _ => None,
    }
}

pub(super) fn baseline(
    output: &Path,
    root: &Path,
    context: &Context,
) -> Result<String, ProtocolError> {
    let name = output
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or_else(invalid)?;
    let package = output.parent().ok_or_else(invalid)?;
    let receipt = read(&output.join("required-server-files.json"))?;
    let parsed: Value = serde_json::from_slice(&receipt).map_err(|_| invalid())?;
    let config = &parsed["config"];
    let config_name = config["configFileName"].as_str().ok_or_else(invalid)?;
    if parsed["version"] != 1
        || config["distDir"] != name
        || config["output"] != "standalone"
        || !matches!(
            config_name,
            "next.config.js" | "next.config.mjs" | "next.config.ts" | "next.config.cjs"
        )
        || config
            .get("configOrigin")
            .is_some_and(|origin| origin != config_name)
    {
        return Err(invalid());
    }
    let files = parsed["files"].as_array().ok_or_else(invalid)?;
    let id = read(&output.join("BUILD_ID"))?;
    let id = std::str::from_utf8(&id).map_err(|_| invalid())?.trim_end();
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(invalid());
    }
    for marker in [
        "BUILD_ID",
        "routes-manifest.json",
        "build-manifest.json",
        "server/pages-manifest.json",
    ] {
        let expected = format!("{name}/{marker}");
        if !files.iter().any(|v| v == expected.as_str()) {
            return Err(invalid());
        }
    }
    for (marker, field) in [
        ("routes-manifest.json", Some("version")),
        ("build-manifest.json", Some("pages")),
        ("server/pages-manifest.json", None),
    ] {
        let document: Value =
            serde_json::from_slice(&read(&output.join(marker))?).map_err(|_| invalid())?;
        if !document.is_object() || field.is_some_and(|key| document.get(key).is_none()) {
            return Err(invalid());
        }
    }
    let standalone_package: Value =
        serde_json::from_slice(&read(&output.join("standalone/package.json"))?)
            .map_err(|_| invalid())?;
    if read(&output.join("standalone/server.js"))?.is_empty() || !standalone_package.is_object() {
        return Err(invalid());
    }
    let manifest = read(&package.join("package.json"))?;
    let deps: Value = serde_json::from_slice(&manifest).map_err(|_| invalid())?;
    if !["dependencies", "devDependencies"]
        .iter()
        .any(|k| deps[*k]["next"].as_str().is_some_and(|s| !s.is_empty()))
    {
        return Err(invalid());
    }
    let config_file = package.join(config_name);
    let config_bytes = read(&config_file)?;
    let config_text = std::str::from_utf8(&config_bytes).map_err(|_| invalid())?;
    // Accept a literal or the common environment override with a literal fallback.
    // Other executable configuration forms are deliberately left undiscovered.
    static DIST: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let dist=DIST.get_or_init(||regex::Regex::new(r#"(?m)(?:^|[\{,])\s*distDir\s*:\s*(?:(process\.env\.[A-Za-z_][A-Za-z0-9_]*)\s*(?:\|\||\?\?)\s*)?["']([^"'\r\n]+)["']\s*[,}]"#).expect("static Next config expression"));
    let mut settings = dist.captures_iter(config_text);
    let setting = settings.next().ok_or_else(invalid)?;
    if settings.next().is_some()
        || (setting.get(1).is_none() && setting.get(2).map(|p| p.as_str()) != Some(name))
    {
        return Err(invalid());
    }
    let relative = |p: &Path| {
        p.strip_prefix(root)
            .ok()
            .and_then(Path::to_str)
            .map(str::to_owned)
            .ok_or_else(invalid)
    };
    let output_relative = relative(output)?;
    let config_relative = relative(&config_file)?;
    let package_relative = relative(&package.join("package.json"))?;
    let tracked = git_bytes(
        root,
        &[
            "--literal-pathspecs",
            "ls-files",
            "-v",
            "-z",
            "--",
            &config_relative,
            &package_relative,
            &output_relative,
        ],
        context,
    )?;
    let mut names = tracked
        .split(|b| *b == 0)
        .filter(|v| !v.is_empty())
        // Status can miss edits to assume-unchanged or skip-worktree entries.
        .map(|v| v.strip_prefix(b"H ").ok_or_else(invalid))
        .collect::<Result<Vec<_>, _>>()?;
    names.sort_unstable();
    let mut expected = [config_relative.as_bytes(), package_relative.as_bytes()];
    expected.sort_unstable();
    if names.as_slice() != expected.as_slice() {
        return Err(invalid());
    }
    git_bytes(
        root,
        &["check-ignore", "--quiet", "--", &output_relative],
        context,
    )
    .map_err(|_| invalid())?;
    // Even with optional locks disabled, diff HEAD can refresh stale stat
    // data on disk and invalidate the scan's index witness. Status refreshes
    // in memory and reports staged and unstaged changes independently.
    let changes = git_bytes(
        root,
        &[
            "--literal-pathspecs",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=no",
            "--no-renames",
            "--ignore-submodules=none",
            "--",
            &config_relative,
            &package_relative,
        ],
        context,
    )
    .map_err(|_| invalid())?;
    if !changes.is_empty() {
        return Err(invalid());
    }
    Ok(hash(
        json(&(
            output_relative,
            hash(&manifest),
            hash(&config_bytes),
            hash(&receipt),
            id,
        ))?
        .as_bytes(),
    ))
}

impl HostBackend {
    pub(super) fn validate_next_output(
        &self,
        record: &Record,
        path: &Path,
        root: &Path,
        git: Option<&Path>,
        context: &Context,
    ) -> Result<String, ProtocolError> {
        super::revalidate::verify_repository_checkout(record, path, root, git, context)?;
        let output = output_directory(path, record.artifact.kind).ok_or_else(invalid)?;
        let value = baseline(output, root, context)?;
        if record.next_output_baseline.as_ref() != Some(&value) && !record.approved_legacy_next() {
            return Err(blocked("next_build_inputs_changed"));
        }
        let path = root.to_str().ok_or_else(invalid)?;
        let retained = self
            .database
            .read(|c| {
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM worktrees w
                JOIN dc2_delivery_protection_heads h ON h.worktree_id=w.worktree_id
                WHERE w.worktree_path=$1 AND h.qualified=1)",
                    [path],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(crate::database::DatabaseError::from)
            })
            .map_err(db_error)?;
        if retained {
            return Err(blocked("qualified_delivery_source"));
        }
        Ok(value)
    }
}
