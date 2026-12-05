//! Version 5 admits only tracked, declared submodules whose complete private
//! administration moves inside this same canonical source. No pointer repair,
//! checkout, fetch, deinitialization or copy-retirement exception is performed.
use super::*;
mod linked;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Component;

const MAX_MODULES: usize = 128;
const MAX_GRAPH_DEPTH: usize = 16;
const MAX_GIT_OUTPUT: usize = 64 * 1024 * 1024;

type Snapshot = [i128; 11];

fn snapshot(m: &Stat) -> Snapshot {
    [
        m.st_dev as i128,
        m.st_ino as i128,
        m.st_mode as i128,
        m.st_uid as i128,
        m.st_gid as i128,
        m.st_nlink as i128,
        m.st_size as i128,
        m.st_mtime as i128,
        m.st_mtime_nsec as i128,
        m.st_ctime as i128,
        m.st_ctime_nsec as i128,
    ]
}

#[derive(Default, Eq, PartialEq)]
pub(super) struct Graph {
    pub(super) manifest: Option<super::manifest_git::Verified>,
    pub(super) private: Option<linked::PrivateModule>,
    markers: BTreeSet<PathBuf>,
    administration: BTreeSet<PathBuf>,
    snapshots: BTreeMap<PathBuf, Snapshot>,
    heads: BTreeMap<PathBuf, Vec<u8>>,
    pub(super) discovered: Vec<super::super::cohort::DiscoveredModule>,
}

struct Context<'a> {
    root: &'a File,
    source: &'a Path,
    owner: (u32, u32),
    budget: &'a Budget,
    discover_members: bool,
}

fn relative(bytes: &[u8]) -> Result<PathBuf, ProtocolError> {
    let path = PathBuf::from(OsString::from_vec(bytes.to_vec()));
    if path.as_os_str().is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(blocked(
            "submodule declaration requires a contained relative path",
        ));
    }
    Ok(path)
}

fn normalized(parent: &Path, target: &Path) -> Result<PathBuf, ProtocolError> {
    let mut result = parent.to_owned();
    for component in target.components() {
        match component {
            Component::Normal(name) => result.push(name),
            Component::CurDir => {}
            Component::ParentDir if result.pop() => {}
            _ => return Err(blocked("submodule Git pointer escapes the prepared source")),
        }
    }
    Ok(result)
}

fn field(record: &[u8], separator: u8) -> Result<(&[u8], &[u8]), ProtocolError> {
    let index = record
        .iter()
        .position(|b| *b == separator)
        .ok_or_else(|| blocked("submodule Git inventory is invalid"))?;
    Ok((&record[..index], &record[index + 1..]))
}

impl Graph {
    pub(super) fn marker(&self, path: &Path) -> bool {
        self.markers.contains(path)
    }

    pub(super) fn administration(&self, path: &Path) -> bool {
        self.administration
            .iter()
            .any(|root| path.starts_with(root))
    }

    pub(super) fn capture(
        root: &File,
        source: &Path,
        owner: (u32, u32),
        budget: &Budget,
    ) -> Result<Self, ProtocolError> {
        Self::capture_mode(root, source, owner, budget, false)
    }

    pub(super) fn capture_for_group(
        root: &File,
        source: &Path,
        owner: (u32, u32),
        budget: &Budget,
    ) -> Result<Self, ProtocolError> {
        Self::capture_mode(root, source, owner, budget, true)
    }

    fn capture_mode(
        root: &File,
        source: &Path,
        owner: (u32, u32),
        budget: &Budget,
        discover_members: bool,
    ) -> Result<Self, ProtocolError> {
        let mut graph = Self::default();
        let context = Context {
            root,
            source,
            owner,
            budget,
            discover_members,
        };
        graph.visit(&context, Path::new(""), Path::new(".git"), 0)?;
        Ok(graph)
    }

    fn file(
        &mut self,
        root: &File,
        path: &Path,
        limit: usize,
        optional: bool,
    ) -> Result<Option<Vec<u8>>, ProtocolError> {
        let opened = unix::openat2(
            root,
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
            unix::ResolveFlags::BENEATH
                | unix::ResolveFlags::NO_SYMLINKS
                | unix::ResolveFlags::NO_XDEV,
        );
        let file = match opened {
            Ok(fd) => File::from(fd),
            Err(rustix::io::Errno::NOENT) if optional => return Ok(None),
            Err(_) => {
                return Err(blocked(
                    "contained submodule metadata cannot be opened without aliases or mounts",
                ));
            }
        };
        let before = unix::fstat(&file).map_err(|_| blocked("submodule metadata unavailable"))?;
        if FileType::from_raw_mode(before.st_mode) != FileType::RegularFile
            || before.st_size < 0
            || before.st_size as u64 > limit as u64
        {
            return Err(blocked(
                "submodule metadata exceeds its regular-file review bound",
            ));
        }
        let mut bytes = Vec::new();
        (&file)
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| blocked("submodule metadata unreadable"))?;
        let after = unix::fstat(&file).map_err(|_| blocked("submodule metadata changed"))?;
        if bytes.len() as i64 != before.st_size || !same_snapshot(&before, &after) {
            return Err(blocked("submodule metadata changed during review"));
        }
        self.snapshots.insert(path.to_owned(), snapshot(&before));
        Ok(Some(bytes))
    }

    fn directory(&mut self, root: &File, path: &Path) -> Result<(), ProtocolError> {
        let directory = File::from(
            unix::openat2(
                root,
                path,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
                unix::ResolveFlags::BENEATH
                    | unix::ResolveFlags::NO_SYMLINKS
                    | unix::ResolveFlags::NO_XDEV,
            )
            .map_err(|_| blocked("submodule directory is external, aliased or mounted"))?,
        );
        let metadata = unix::fstat(&directory)
            .map_err(|_| blocked("submodule directory metadata unavailable"))?;
        self.snapshots.insert(path.to_owned(), snapshot(&metadata));
        Ok(())
    }

    fn git(
        source: &Path,
        owner: (u32, u32),
        arguments: &[&str],
        budget: &Budget,
    ) -> Result<Vec<u8>, ProtocolError> {
        budget.check()?;
        if owner.0 == 0 {
            return Err(blocked(
                "submodule review requires its verified non-root execution account",
            ));
        }
        let mut complete = vec![
            "--no-optional-locks",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ];
        complete.extend_from_slice(arguments);
        let remaining = budget
            .deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(30));
        let output = super::super::super::run_git_arguments_complete(
            source,
            Some(owner),
            &complete,
            remaining,
            MAX_GIT_OUTPUT,
        )
        .map_err(|_| {
            blocked("submodule Git observation exceeded its supported time or output bound")
        })?;
        budget.check()?;
        if !output.status.success() {
            return Err(blocked(
                "contained submodule Git identity cannot be verified",
            ));
        }
        Ok(output.stdout)
    }

    fn visit(
        &mut self,
        context: &Context<'_>,
        worktree: &Path,
        admin: &Path,
        depth: usize,
    ) -> Result<(), ProtocolError> {
        let (root, source, owner, budget) =
            (context.root, context.source, context.owner, context.budget);
        budget.check()?;
        if depth > MAX_GRAPH_DEPTH {
            return Err(blocked(
                "contained submodule graph exceeds its supported depth",
            ));
        }
        let declaration = worktree.join(".gitmodules");
        if self.file(root, &declaration, 1024 * 1024, true)?.is_none() {
            return Ok(());
        }
        // Read the real index through the same non-root Git observer. Stage-zero
        // gitlinks and a tracked .gitmodules file are necessary; a text marker
        // or an untracked nested repository cannot grant admission.
        self.file(root, &admin.join("index"), MAX_GIT_OUTPUT, false)?;
        let output = Self::git(
            &source.join(worktree),
            owner,
            &["ls-files", "--stage", "-z"],
            budget,
        )?;
        let mut links = BTreeSet::new();
        let mut declared_tracked = false;
        for record in output.split(|b| *b == 0).filter(|v| !v.is_empty()) {
            let (metadata, path) = field(record, b'\t')?;
            let fields = metadata.split(|b| *b == b' ').collect::<Vec<_>>();
            if fields.len() != 3 {
                return Err(blocked("submodule index inventory is invalid"));
            }
            if path == b".gitmodules" {
                if fields[2] != b"0" || !matches!(fields[0], b"100644" | b"100755") {
                    return Err(blocked(
                        "submodule declarations have an unresolved or invalid index entry",
                    ));
                }
                declared_tracked = true;
            }
            if fields[0] == b"160000" {
                if fields[2] != b"0" {
                    return Err(blocked("submodule gitlink is unresolved"));
                }
                links.insert(relative(path)?);
            }
        }
        if links.is_empty() {
            return Ok(());
        }
        if !declared_tracked {
            return Err(blocked("contained submodule declarations must be tracked"));
        }
        let declared = Self::git(
            &source.join(worktree),
            owner,
            &[
                "config",
                "--null",
                "--file",
                ".gitmodules",
                "--get-regexp",
                r"^submodule\..*\.path$",
            ],
            budget,
        )?;
        let mut declarations = BTreeMap::new();
        for record in declared.split(|b| *b == 0).filter(|v| !v.is_empty()) {
            let (key, path) = field(record, b'\n')?;
            let name = key
                .strip_prefix(b"submodule.")
                .and_then(|k| k.strip_suffix(b".path"))
                .ok_or_else(|| blocked("submodule declaration inventory is invalid"))?;
            let name = relative(name)?;
            let path = relative(path)?;
            if declarations.insert(path, name).is_some() {
                return Err(blocked("submodule paths are ambiguous"));
            }
        }
        for link in links {
            let path = worktree.join(&link);
            let marker = path.join(".git");
            let Some(pointer) = self.file(root, &marker, 4096, true)? else {
                continue;
            };
            let name = declarations
                .get(&link)
                .ok_or_else(|| blocked("initialized gitlink has no exact tracked declaration"))?;
            let pointer = pointer
                .strip_prefix(b"gitdir: ")
                .map(|p| p.strip_suffix(b"\n").unwrap_or(p))
                .filter(|p| !p.is_empty() && !p.iter().any(|b| matches!(b, 0 | b'\n' | b'\r')))
                .ok_or_else(|| blocked("tracked submodule Git pointer is invalid"))?;
            let private = normalized(&path, Path::new(&OsString::from_vec(pointer.to_vec())))?;
            let expected = admin.join("modules").join(name);
            if private != expected {
                return Err(blocked(
                    "submodule does not use its exact contained private Git directory",
                ));
            }
            if self.markers.len() >= MAX_MODULES {
                return Err(blocked(
                    "contained submodule graph exceeds its supported module count",
                ));
            }
            self.directory(root, &path)?;
            self.directory(root, &private)?;
            for file in ["config", "HEAD", "index"] {
                self.file(root, &private.join(file), MAX_GIT_OUTPUT, false)?;
            }
            for file in [
                "commondir",
                "objects/info/alternates",
                "objects/info/http-alternates",
            ] {
                if self
                    .file(root, &private.join(file), 4096, true)?
                    .is_some_and(|bytes| !bytes.is_empty())
                {
                    return Err(blocked(
                        "submodule has shared or external Git administration",
                    ));
                }
            }
            let absolute = source.join(&path);
            let worktree_pointer = Self::git(
                &absolute,
                owner,
                &["config", "--local", "--get", "core.worktree"],
                budget,
            )?;
            let worktree_pointer = worktree_pointer
                .strip_suffix(b"\n")
                .unwrap_or(&worktree_pointer);
            if normalized(
                &private,
                Path::new(&OsString::from_vec(worktree_pointer.to_vec())),
            )? != path
            {
                return Err(blocked(
                    "submodule worktree pointer requires an external path or repair",
                ));
            }
            let identity = Self::git(
                &absolute,
                owner,
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--show-toplevel",
                    "--absolute-git-dir",
                    "--git-common-dir",
                ],
                budget,
            )?;
            let lines = identity
                .split(|b| *b == b'\n')
                .filter(|v| !v.is_empty())
                .collect::<Vec<_>>();
            let git_path = source.join(&private);
            if lines
                != vec![
                    absolute.as_os_str().as_bytes(),
                    git_path.as_os_str().as_bytes(),
                    git_path.as_os_str().as_bytes(),
                ]
            {
                return Err(blocked(
                    "submodule native Git scope differs from its declared contained identity",
                ));
            }
            let worktrees = Self::git(
                &absolute,
                owner,
                &["worktree", "list", "--porcelain", "-z"],
                budget,
            )?;
            let paths = worktrees
                .split(|b| *b == 0)
                .filter_map(|entry| entry.strip_prefix(b"worktree "))
                .collect::<Vec<_>>();
            // Git versions can report a submodule's sole main worktree as its
            // private admin path; core.worktree and rev-parse above prove the
            // actual checkout. Any additional native worktree remains unsafe.
            if paths.is_empty()
                || (paths[0] != absolute.as_os_str().as_bytes()
                    && paths[0] != git_path.as_os_str().as_bytes())
            {
                if !context.discover_members {
                    return Err(blocked("a submodule has another native worktree interest"));
                }
                return Err(blocked(
                    "submodule main membership does not name its verified working tree or administration",
                ));
            }
            if !context.discover_members && paths.len() != 1 {
                return Err(blocked("a submodule has another native worktree interest"));
            }
            if context.discover_members {
                self.discovered
                    .push(super::super::cohort::DiscoveredModule {
                        worktree_relative: path.clone(),
                        common_relative: private.clone(),
                        membership_porcelain: worktrees,
                    });
            }
            let head = checked_out_head(&absolute, owner)?;
            self.heads.insert(path.clone(), head);
            self.markers.insert(marker);
            self.administration.insert(
                private
                    .strip_prefix(".git")
                    .map_err(|_| blocked("submodule private Git scope escaped the source"))?
                    .to_owned(),
            );
            self.visit(context, &path, &private, depth + 1)?;
        }
        Ok(())
    }
}
