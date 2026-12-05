//! An initialized module with a private Git directory owned by one linked
//! parent checkout. Only its .git path and the value of core.worktree may move.
use super::*;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::repository::relocation::fingerprint_v3) struct PrivateModule {
    pub(super) name: String,
    pub(in crate::repository::relocation::fingerprint_v3) marker: PathBuf,
    pub(in crate::repository::relocation::fingerprint_v3) config: PathBuf,
    pub(in crate::repository::relocation::fingerprint_v3) worktree: PathBuf,
    pub(in crate::repository::relocation::fingerprint_v3) admin: PathBuf,
    head: Vec<u8>,
    gitlink: Vec<u8>,
    worktree_pointer: Vec<u8>,
}

fn invalid() -> ProtocolError {
    blocked(
        "linked submodule does not have one exact tracked checkout and its own private Git directory",
    )
}

impl Graph {
    pub(in crate::repository::relocation::fingerprint_v3) fn capture_private(
        source: &Path,
        git: &Path,
        name: &str,
        owner: (u32, u32),
        budget: &Budget,
    ) -> Result<Self, ProtocolError> {
        if name.is_empty()
            || name.len() > 200
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            || !matches!(
                Path::new(name).components().collect::<Vec<_>>().as_slice(),
                [Component::Normal(_)]
            )
            || name.starts_with('.')
        {
            return Err(invalid());
        }
        let directory = crate::storage::fs::open_directory(source)?;
        let git_directory = crate::storage::fs::open_directory(git)?;
        let worktree = source.join(name);
        let location = Path::new("modules").join(name);
        let admin = git.join(&location);
        let marker = Path::new(name).join(".git");
        let mut graph = Self::default();
        graph.directory(&directory, Path::new(name))?;
        graph.directory(&git_directory, &location)?;
        graph.file(&directory, Path::new(".gitmodules"), 1024 * 1024, false)?;
        graph.file(&git_directory, Path::new("index"), MAX_GIT_OUTPUT, false)?;
        if !crate::storage::fs::absent(&worktree.join(".gitmodules"))? {
            return Err(invalid());
        }
        let staged = Self::git(
            source,
            owner,
            &["ls-files", "--stage", "-z", "--", ".gitmodules", name],
            budget,
        )?;
        let mut declaration = false;
        let mut gitlink = None;
        for row in staged.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let (entry, path) = field(row, b'\t')?;
            let fields = entry.split(|b| *b == b' ').collect::<Vec<_>>();
            if fields.len() != 3 || fields[2] != b"0" {
                return Err(invalid());
            }
            if path == b".gitmodules" && matches!(fields[0], b"100644" | b"100755") && !declaration
            {
                declaration = true;
            } else if path == name.as_bytes() && fields[0] == b"160000" && gitlink.is_none() {
                gitlink = Some(fields[1].to_owned());
            } else {
                return Err(invalid());
            }
        }
        if !declaration {
            return Err(invalid());
        }
        let gitlink = gitlink.ok_or_else(invalid)?;
        let declarations = Self::git(
            source,
            owner,
            &[
                "config",
                "--no-includes",
                "--null",
                "--file",
                ".gitmodules",
                "--get-regexp",
                r"^submodule\..*\.path$",
            ],
            budget,
        )?;
        let matches = declarations
            .split(|b| *b == 0)
            .filter(|v| !v.is_empty())
            .map(|r| field(r, b'\n'))
            .collect::<Result<Vec<_>, _>>()?;
        let matches = matches
            .into_iter()
            .filter(|(_, path)| *path == name.as_bytes())
            .map(|(key, _)| key)
            .collect::<Vec<_>>();
        let key = format!("submodule.{name}.path");
        if matches != [key.as_bytes()] {
            return Err(invalid());
        }
        let gitfile = graph
            .file(&directory, &marker, 4096, false)?
            .ok_or_else(invalid)?;
        let path = gitfile
            .strip_prefix(b"gitdir: ")
            .and_then(|b| b.strip_suffix(b"\n"))
            .ok_or_else(invalid)?;
        if worktree
            .join(OsString::from_vec(path.to_vec()))
            .canonicalize()
            .ok()
            .as_deref()
            != Some(&admin)
        {
            return Err(invalid());
        }
        for entry in [
            "commondir",
            "worktrees",
            "objects/info/alternates",
            "objects/info/http-alternates",
        ] {
            if !crate::storage::fs::absent(&admin.join(entry))? {
                return Err(invalid());
            }
        }
        for f in ["HEAD", "index", "config"] {
            graph.file(&git_directory, &location.join(f), MAX_GIT_OUTPUT, false)?;
        }
        let identity = Self::git(
            &worktree,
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
        let expected = [
            worktree.as_os_str().as_bytes(),
            admin.as_os_str().as_bytes(),
            admin.as_os_str().as_bytes(),
        ];
        if identity
            .split(|b| *b == b'\n')
            .filter(|v| !v.is_empty())
            .collect::<Vec<_>>()
            != expected
        {
            return Err(invalid());
        }
        let porcelain = Self::git(
            &worktree,
            owner,
            &["worktree", "list", "--porcelain", "-z"],
            budget,
        )?;
        let members = porcelain
            .split(|b| *b == 0)
            .filter_map(|b| b.strip_prefix(b"worktree "))
            .collect::<Vec<_>>();
        if members.len() != 1 || (members[0] != expected[0] && members[0] != expected[1]) {
            return Err(invalid());
        }
        let observed = Self::git(
            &worktree,
            owner,
            &[
                "config",
                "--local",
                "--no-includes",
                "--get-all",
                "core.worktree",
            ],
            budget,
        )?;
        let worktree_pointer = observed
            .strip_suffix(b"\n")
            .filter(|p| !p.is_empty() && !p.contains(&b'\n'))
            .ok_or_else(invalid)?
            .to_owned();
        if admin
            .join(OsString::from_vec(worktree_pointer.clone()))
            .canonicalize()
            .ok()
            .as_deref()
            != Some(&worktree)
        {
            return Err(invalid());
        }
        let head = Self::git(
            &worktree,
            owner,
            &["rev-parse", "--verify", "HEAD^{commit}"],
            budget,
        )?;
        graph.markers.insert(marker.clone());
        graph.administration.insert(location.clone());
        graph.private = Some(PrivateModule {
            name: name.into(),
            marker,
            config: location.join("config"),
            worktree,
            admin,
            head,
            gitlink,
            worktree_pointer,
        });
        Ok(graph)
    }
}

impl PrivateModule {
    pub(in crate::repository::relocation::fingerprint_v3) fn bind(&self, digest: &mut Sha256) {
        digest.update(b"\0private-linked-submodule-v1\0");
        for value in [
            self.name.as_bytes(),
            self.head.as_slice(),
            self.gitlink.as_slice(),
        ] {
            digest.update((value.len() as u64).to_be_bytes());
            digest.update(value);
        }
    }

    /// Keep all config bytes except the separately verified path value.
    pub(in crate::repository::relocation::fingerprint_v3) fn bind_config(
        &self,
        bytes: &[u8],
        digest: &mut Sha256,
    ) -> Result<(), ProtocolError> {
        let mut core = false;
        let mut replaced = false;
        for line in bytes.split_inclusive(|b| *b == b'\n') {
            let text = line.strip_suffix(b"\n").unwrap_or(line);
            let trimmed = text.trim_ascii_start();
            if trimmed.starts_with(b"[") {
                let lower = trimmed.to_ascii_lowercase();
                if lower.starts_with(b"[include") {
                    return Err(invalid());
                }
                core = lower == b"[core]";
            }
            if core && text.strip_prefix(b"\tworktree = ") == Some(self.worktree_pointer.as_slice())
            {
                if replaced {
                    return Err(invalid());
                }
                replaced = true;
                digest.update(b"\0verified-core-worktree\0");
            } else {
                digest.update((line.len() as u64).to_be_bytes());
                digest.update(line);
            }
        }
        if !replaced {
            return Err(invalid());
        }
        Ok(())
    }
}
