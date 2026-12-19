//! A target proof never supplies recovery evidence. Keep the full
//! ancestry walk and exclude only ordinary attached sibling registrations.
use super::*;

pub(super) struct Roster {
    pub refs: batch::Roster,
    fixed: Vec<String>,
    ancestors: Vec<(u64, u64)>,
    branches: BTreeSet<String>,
    pub attached: BTreeSet<PathBuf>,
}

impl Roster {
    pub fn new(binding: &CheckoutBinding) -> Result<Self, ProtocolError> {
        let ancestors = binding
            .path
            .ancestors()
            .map(fs::identity)
            .collect::<Result<_, _>>()?;
        Ok(Self {
            refs: batch::Roster::default(),
            fixed: Vec::new(),
            ancestors,
            branches: BTreeSet::new(),
            attached: BTreeSet::new(),
        })
    }

    pub fn push(
        &mut self,
        binding: &CheckoutBinding,
        member: &Path,
        row: &[u8],
        identity: Option<(u64, u64)>,
        digest: &str,
    ) {
        let fields = row.split(|b| *b == 0).collect::<Vec<_>>();
        let target = &binding.path;
        if member != binding.canonical_path
            && member != binding.primary_path
            && !target.starts_with(member)
            && !member.starts_with(target)
            && let Some(identity) = identity
            && !self.ancestors.contains(&identity)
            && let [_, head, branch, b"", b""] = fields.as_slice()
            && let Some(name) = branch.strip_prefix(b"branch refs/heads/")
            && let Ok(name) = std::str::from_utf8(name)
            && !name.is_empty()
            && binding.branch_name.as_deref() != Some(name)
            && let Some(head) = head.strip_prefix(b"HEAD ")
            && let Ok(head) = std::str::from_utf8(head)
            && oid(head)
            && self.branches.insert(name.to_owned())
        {
            self.attached.insert(member.to_owned());
        } else {
            self.fixed.push(digest.to_owned());
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn digest(
        self,
        binding: &CheckoutBinding,
        git_dir: &str,
        common: &str,
        head: &str,
        branch: Option<&str>,
        local: &[(String, String)],
        flags: &[u8],
        probe: &mut GitProbe,
    ) -> Result<Option<String>, ProtocolError> {
        let Some(branch) = branch.filter(|name| binding.branch_name.as_deref() == Some(*name))
        else {
            return Ok(None);
        };
        let selected = format!("refs/heads/{branch}");
        if !local
            .iter()
            .any(|(name, tip)| name == &selected && tip == head)
        {
            return Ok(None);
        }
        let admin = Path::new(git_dir);
        if admin.parent() != Some(Path::new(common).join("worktrees").as_path()) {
            return Ok(None);
        }
        let pointers = [
            probe.index(&binding.path.join(".git"))?,
            probe.index(&admin.join("gitdir"))?,
            probe.index(&admin.join("commondir"))?,
            probe.index(&admin.join("HEAD"))?,
        ];
        if pointers.iter().any(Option::is_none) {
            return Ok(None);
        }
        Ok(Some(hash(
            json(&(
                "linked-target-v1",
                self.fixed,
                self.ancestors,
                fs::identity(admin)?,
                pointers,
                self.refs.alias_digest()?,
                hash(flags),
            ))?
            .as_bytes(),
        )))
    }
}
