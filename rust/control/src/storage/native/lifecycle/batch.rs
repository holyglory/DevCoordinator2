//! A linked batch still reviews the complete ordered roster and ref set.
//! Only a verified forward move of an existing, retained branch may vary.
use super::*;
use crate::storage::lifecycle::BatchGitProof;
use std::collections::BTreeMap;

// Keep review storage bounded even for repositories with a very large ref
// set. Outside these bounds retain the original exact comparison.
// At 200 targets the old proof budget was 200 * 256 attached branches.
// Share it across the selection, up to 4096 for smaller groups.
const MAX_BRANCHES: usize = 4096;
const MAX_PLAN_BRANCHES: usize = 200 * 256;
const MAX_ADVANCES: usize = 32;

#[derive(Default)]
pub(super) struct Roster {
    pub rows: Vec<String>,
    branches: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
    ambiguous: bool,
    capacity: usize,
}

impl Roster {
    pub fn for_selection(count: usize) -> Self {
        Self {
            capacity: MAX_BRANCHES.min(MAX_PLAN_BRANCHES / count.max(1)),
            ..Self::default()
        }
    }

    pub fn push(
        &mut self,
        row: &[u8],
        identity: Option<(u64, u64)>,
        retained: bool,
        exact: &str,
    ) -> Result<(), ProtocolError> {
        // Keep selected, detached, locked, prunable and unfamiliar records
        // byte-exact. A missing directory cannot supply a movable tip.
        let fields = row.split(|b| *b == 0).collect::<Vec<_>>();
        if retained
            && let Some(identity) = identity
            && let [path, head, branch, b"", b""] = fields.as_slice()
            && let Some(name) = branch.strip_prefix(b"branch refs/heads/")
            && let Ok(name) = std::str::from_utf8(name)
            && !name.is_empty()
            && let Some(tip) = head.strip_prefix(b"HEAD ")
            && let Ok(tip) = std::str::from_utf8(tip)
            && oid(tip)
        {
            if self.branches.len() >= self.capacity
                || self
                    .branches
                    .insert(name.to_owned(), tip.to_owned())
                    .is_some()
            {
                self.ambiguous = true;
            }
            self.rows
                .push(hash(json(&(path, branch, identity))?.as_bytes()));
        } else {
            self.rows.push(exact.to_owned());
        }
        Ok(())
    }

    /// Keep every symbolic target in the scoped proof, then reconstruct
    /// the original two-column listing for the exact/legacy comparison.
    pub fn bind_aliases(&mut self, listing: &[u8]) -> Result<Vec<u8>, ProtocolError> {
        let invalid = || blocked("checkout_refs_unverified");
        let text = std::str::from_utf8(listing).map_err(|_| invalid())?;
        let mut exact = Vec::with_capacity(listing.len());
        for line in text.lines() {
            let (entry, target) = line.rsplit_once('\0').ok_or_else(invalid)?;
            if !target.is_empty() {
                let (name, _) = entry.split_once('\0').ok_or_else(invalid)?;
                self.aliases.insert(name.to_owned(), target.to_owned());
            }
            exact.extend_from_slice(entry.as_bytes());
            exact.push(b'\n');
        }
        Ok(exact)
    }

    pub fn alias_digest(&self) -> Result<String, ProtocolError> {
        Ok(hash(json(&self.aliases)?.as_bytes()))
    }

    pub fn proof(
        self,
        local: &[(String, String)],
        remote: Option<&[u8]>,
        selected: Option<&str>,
        upstream: Option<&str>,
        bind_private_state: impl FnOnce(&[u8]) -> Result<String, ProtocolError>,
    ) -> Result<Option<BatchGitProof>, ProtocolError> {
        if self.ambiguous || selected.is_some_and(|name| self.branches.contains_key(name)) {
            return Ok(None);
        }
        let mut tips = Vec::new();
        let mut matched = BTreeSet::new();
        let mut local_refs = Vec::new();
        for (name, value) in local {
            let alias = self.aliases.get(name);
            let branch = name.strip_prefix("refs/heads/").filter(|_| alias.is_none());
            // A clone's origin/HEAD follows its tracking branch on push.
            // Preserve the alias itself, even if a different destination
            // would currently resolve to exactly the same commit.
            let tracking = match (name.as_str(), alias) {
                ("refs/remotes/origin/HEAD", Some(target)) => {
                    target.strip_prefix("refs/remotes/origin/")
                }
                (_, None) => name.strip_prefix("refs/remotes/origin/"),
                _ => None,
            };
            let peer = branch.or(tracking).and_then(|name| self.branches.get(name));
            if let (Some(branch), Some(head)) = (branch, peer)
                && (head != value || !matched.insert(branch))
            {
                // The ref and the worktree must agree in this observation.
                return Ok(None);
            }
            let fixed = if peer.is_some()
                && Some(name.as_str()) != upstream
                && alias.is_none_or(|target| Some(target.as_str()) != upstream)
            {
                tips.push(value.clone());
                None
            } else {
                Some(value)
            };
            local_refs.push((name, fixed));
        }
        if matched.len() != self.branches.len() {
            return Ok(None);
        }
        let mut remote_refs = Vec::new();
        if let Some(listing) = remote {
            let Ok(listing) = std::str::from_utf8(listing) else {
                return Ok(None);
            };
            for line in listing.lines() {
                let Some((tip, name)) = line.split_once('\t') else {
                    return Ok(None);
                };
                let fixed = if name.strip_prefix("refs/heads/").is_some_and(|branch| {
                    self.branches.contains_key(branch)
                        && upstream.and_then(|u| u.strip_prefix("refs/remotes/origin/"))
                            != Some(branch)
                }) {
                    tips.push(tip.to_owned());
                    None
                } else {
                    Some(tip)
                };
                remote_refs.push((name, fixed));
            }
        }
        if tips.len() > self.capacity * 3 + 1 {
            return Ok(None);
        }
        let scope = hash(json(&(self.rows, local_refs, remote.is_some(), remote_refs))?.as_bytes());
        Ok(Some(BatchGitProof {
            fingerprint: bind_private_state(scope.as_bytes())?,
            tips,
        }))
    }
}

pub(super) fn verify(
    expected: &BatchGitProof,
    current: Option<&BatchGitProof>,
    path: &Path,
    context: &Context,
    mut probe: Option<&mut GitProbe>,
) -> Result<(), ProtocolError> {
    let changed = || blocked("checkout_git_changed");
    let actual = current.ok_or_else(changed)?;
    if expected.fingerprint != actual.fingerprint || expected.tips.len() != actual.tips.len() {
        return Err(changed());
    }
    // A push often changes three refs by the same pair of commits. Check
    // that ancestry once, using the existing bounded non-root Git runner.
    let mut advances = BTreeSet::new();
    for (old, new) in expected.tips.iter().zip(&actual.tips) {
        if old == new || !advances.insert((old, new)) {
            continue;
        }
        check_deadline(context)?;
        if advances.len() > MAX_ADVANCES || !oid(old) || !oid(new) {
            return Err(changed());
        }
        let args = [
            "--no-replace-objects",
            "merge-base",
            "--is-ancestor",
            old,
            new,
        ];
        let result = if let Some(probe) = &mut probe {
            probe.read(path, &args, context, false)
        } else {
            git_bytes_with_stderr(path, &args, context)
        };
        match result {
            Ok((output, warnings)) if output.is_empty() && warnings.is_empty() => {}
            Err(error) if error.message == GIT_PENDING => return Err(error),
            _ => return Err(changed()),
        }
    }
    Ok(())
}
