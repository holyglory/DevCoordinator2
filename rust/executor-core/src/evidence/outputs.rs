//! Output roots are either newly allocated per run or an explicitly configured
//! repository directory. Never remove the latter or credit its unchanged files.
use super::*;
use rustix::io::Errno;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Default)]
pub(crate) struct Outputs {
    managed: BTreeMap<String, File>,
    previous: BTreeMap<String, HashSet<FileVersion>>,
}

#[derive(Debug, Hash, PartialEq, Eq)]
pub(super) struct FileVersion(u64, u64, u64, i64, i64);

fn version(m: &fs::Metadata) -> FileVersion {
    FileVersion(m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec())
}

fn io(error: impl std::fmt::Display) -> ExecutorError {
    ExecutorError::new(format!("cannot prepare retained output: {error}"))
}

fn subdirectory(parent: &File, name: &str, exclusive: bool) -> Result<File, ExecutorError> {
    match unix_fs::mkdirat(parent, name, Mode::from_raw_mode(0o700)) {
        Ok(()) => (),
        Err(Errno::EXIST) if !exclusive => (),
        Err(error) => return Err(io(error)),
    }
    let dir = open_directory_at(parent, name).map_err(io)?;
    let stat = dir.metadata().map_err(io)?;
    if stat.uid() != rustix::process::geteuid().as_raw() || stat.mode() & 0o077 != 0 {
        return Err(ExecutorError::new("managed output must be owner-only"));
    }
    Ok(dir)
}

impl Outputs {
    pub(crate) fn prepare(
        worktree: &Path,
        current: &Path,
        run_id: &str,
        check: &str,
        specs: &[RetainedArtifactSpec],
        env: &mut BTreeMap<String, String>,
        private: bool,
    ) -> Result<Self, ExecutorError> {
        let mut result = Self::default();
        if specs.is_empty() || private {
            return Ok(result);
        }
        let count = specs.iter().filter(|s| s.path.is_empty()).count();
        if count > 0 {
            let current_dir = open_directory_path(current, "current directory")?;
            let scratch = open_directory_at(&current_dir, "scratch").map_err(io)?;
            let leaf = subdirectory(&scratch, check, false)?;
            let output = subdirectory(&leaf, run_id, true)?;
            let path = current.join("scratch").join(check).join(run_id);
            env.insert(
                "DEVCOORDINATOR_OUTPUT_ROOT".into(),
                path.to_string_lossy().into_owned(),
            );
            for spec in specs.iter().filter(|s| s.path.is_empty()) {
                result
                    .managed
                    .insert(spec.name.clone(), subdirectory(&output, &spec.name, true)?);
                if count == 1 {
                    env.insert(
                        "DEVCOORDINATOR_OUTPUT_DIR".into(),
                        path.join(&spec.name).to_string_lossy().into_owned(),
                    );
                }
            }
        }
        let root = open_directory_path(worktree, "worktree")?;
        for spec in specs.iter().filter(|s| !s.path.is_empty()) {
            let mut versions = HashSet::new();
            if let Some(selected) = existing(&root, &spec.path)? {
                collect(&selected, &mut versions, &mut 0, 0)?;
            }
            result.previous.insert(spec.name.clone(), versions);
        }
        Ok(result)
    }

    pub(super) fn source(
        &self,
        root: &File,
        spec: &RetainedArtifactSpec,
    ) -> Result<File, ExecutorError> {
        if spec.path.is_empty() {
            return self
                .managed
                .get(&spec.name)
                .ok_or_else(|| ExecutorError::new("managed output directory is missing"))?
                .try_clone()
                .map_err(io);
        }
        validate_relative(&spec.path)?;
        open_relative_directory(root, &spec.path)
    }
    pub(super) fn previous(&self, name: &str) -> Option<&HashSet<FileVersion>> {
        self.previous.get(name)
    }
}

fn existing(root: &File, path: &str) -> Result<Option<File>, ExecutorError> {
    validate_relative(path)?;
    let mut directory = root.try_clone().map_err(io)?;
    for component in path.split('/') {
        match open_directory_at(&directory, component) {
            Ok(next) => directory = next,
            Err(Errno::NOENT) => return Ok(None),
            Err(error) => return Err(io(error)),
        }
    }
    Ok(Some(directory))
}

fn collect(
    dir: &File,
    versions: &mut HashSet<FileVersion>,
    visited: &mut usize,
    depth: usize,
) -> Result<(), ExecutorError> {
    if depth > 256 {
        return Err(ExecutorError::new("retained output paths are too deep"));
    }
    for name in directory_names(dir)? {
        *visited += 1;
        if *visited > MAX_RETAINED_ARTIFACT_FILES * 2 {
            return Err(ExecutorError::new(
                "too many prior outputs, use a managed output directory",
            ));
        }
        match open_directory_at(dir, &name) {
            Ok(child) => collect(&child, versions, visited, depth + 1)?,
            Err(Errno::NOTDIR) => {
                let stat = open_regular_file_at(dir, &name)?.metadata().map_err(io)?;
                if !stat.is_file() || stat.nlink() != 1 {
                    return Err(ExecutorError::new(
                        "retained outputs must be independent regular files",
                    ));
                }
                versions.insert(version(&stat));
            }
            Err(error) => return Err(io(error)),
        }
    }
    Ok(())
}

pub(super) fn unchanged(previous: Option<&HashSet<FileVersion>>, metadata: &fs::Metadata) -> bool {
    previous.is_some_and(|files| files.contains(&version(metadata)))
}
