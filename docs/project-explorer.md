# Projects, branches and local copies

A project represents a product. It can contain several source repositories,
independent clones of those sources, linked worktrees, immutable deployment
generations and build output. A repository name or Git remote URL alone does
not establish project ownership. An administrator assigns that ownership with
`project.configure`; `project.context` supplies the same explicit membership to
other Console pages.

## Repository and worktree links

`project.context` accepts up to 200 registered `repository_ids`. The usual
request reads only project memberships. Set `include_worktrees` to `true`
to also request `repositories` from the same registry snapshot. Each row
has the authorized physical `repository_id`, its `access_role`, and up to 32
`worktree_ids` in ID order. This includes active repositories outside a
project. The response omits inaccessible repositories and private paths.
The role is `administrator` for local and global administrators, `operator`
for a caller with operator access on that repository and `viewer` otherwise.
An individual deployment grant never conveys server administrator rights.
To continue a row with a `next_worktree_id`, request just that repository
with `include_worktrees` enabled and pass the cursor as `after_worktree_id`.

`parent_repository_id` identifies one active, visible parent explicitly
registered for this physical repository. A self-reference contributes no
parent. Repeated claims for the same parent agree. Conflicting parents, an
archived parent, and a missing or inaccessible parent leave the field null.
Grouping never changes the repository that owns a worktree or grants access
to another repository. Each operation still checks the caller's permissions.

To select one worktree within a project, pass only the canonical source ID in
`repository_ids` and add `worktree_scope` to `project.context`. Omit
`include_worktrees` and the outer cursor. For example, a search can use

```json
{
  "repository_ids": ["source-id"],
  "worktree_scope": {
    "project_id": "project-id",
    "repository_id": "source-id",
    "query": "feature"
  }
}
```

Only this request adds `worktree_page`. Its `worktrees` array contains up
to 32 visible registrations in worktree ID order across the source and its
explicitly adopted physical repositories. Each entry has the physical
`repository_id`, `worktree_id`, effective `access_role`, `primary` and
`branch_name`. A primary must match the source's recorded primary checkout
and registered root. A branch label needs a matching local observation for
the same physical checkout and head. Use the worktree ID when the label is
null, including detached heads and registrations awaiting refresh. The
selector excludes archived or merged repositories, conflicting parent
claims, known missing checkouts and observations without a registration.
No path, Git command or project refresh is needed to read the page.

The optional `query` matches a literal substring of the branch label,
physical repository ID or worktree ID, ignoring case. It accepts up to
200 UTF-8 bytes. Continue with the same scope and query, passing the
page's `next_worktree_id` as `worktree_scope.after_worktree_id` until the
response cursor is null. For an exact lookup, pass `worktree_scope.worktree_id`
without a query or cursor. Recheck that the returned physical repository
matches the selection. An empty page means no visible matching registration.

Join a `test.list` row or a managed `deployment.list` or `deployment.status`
result by the exact pair of `repository_id` and `worktree_id`. The deployment
keeps its original worktree when an explicit candidate supplies a generation.
In that case `generation_source_worktree_id` identifies the candidate when
its recorded path matches the registration or a committed move. Only the
current generation contributes this link. Older receipts without explicit
origins and ordinary applies omit it. Observed deployments omit both links.
For current checkout availability, deployment readiness and measured usage
attribution, consult the checkout inspection, live status and usage
producer respectively.

## Linked copies backed by a bare Git store

For an existing linked working copy whose Git store has no primary checkout,
use the local administrator's normal `project.configure` request. Retain the
project ID, expected revision, roots and adopted repository memberships.
Add `bare_worktrees` with one entry per working copy. Set `path` to the exact
physical directory inside a declared project root. Include `original_path`
when an earlier location still resolves to that same directory. Listing
both names lets the Coordinator verify Git's existing return pointer without
changing configuration, branches, files or links. Omitted entries stay
recorded. The project can hold up to 16 of these bounded observations.

After the next local refresh an administrator can use `project.status` to
check `bare_worktrees` and `project.bare_worktree_count`. Each record shows
the actual store, current branch or detached head, commit, observation time
and measured space. The storage totals count each shared store once. A store
outside declared roots keeps its size unknown. No primary checkout, execution
grant, removal permission or branch retirement record is created.

The working copy and its in-scope Git store are measured independently.
Slow scans resume in short turns within the observation deadline, leaving
time to verify the Git pointers and head again. If a scan cannot finish,
the copy’s `allocated_bytes` or the store’s `git_store_bytes` stays `null`.
The affected storage totals stay unknown and `storage.unmeasured_count`
includes the missing allocation. A verified copy can still refresh
successfully. Check the affected directory for unsupported files or slow
storage and run a fresh local refresh to measure it again.

Run `project.refresh` again with a fresh request key after resolving a terminal
observation failure. A changed owner, replaced directory, broken lookup path
or inconsistent Git pointer keeps the prior observation with an error and
leaves current space unknown. The other copies can still refresh.

## Refresh project inventory

The Explorer opens saved inventory immediately and requests a fresh local and
GitHub observation. A failed refresh leaves the last successful observation
visible with its age and failure. Unknown space and remote preservation remain
unknown rather than appearing as zero bytes or a successful backup.

Refresh first publishes the branch and checkout lists for all authorized
repositories. Explorer reads the first available inventory and checks again
when all inventories have been attempted. It keeps the refresh indicator
visible while the worker inspects individual copies and contacts GitHub.
You can read a new branch head during inspection. A missing cleanliness or
remote observation is still unknown.

You can keep large branch and worktree collections. Each clone has separate
Git output limits of 8 MiB for branches and 1 MiB for worktrees. Local branch
updates use pages of 256 and publish together for that clone. GitHub has
its own 8 MiB budget for branch names and heads. For a remote listing with
multiple pages the worker checks the whole list again, including order and
commit IDs, before publishing it. A missing page or changed head leaves the
previous list intact. Only a complete list can establish absence.

Use the `inventory_revision` from `project.status`, `project.branch.list` or
`project.checkout.list` to group pages. Pass the next cursor with the same
filters. If the inventory or your access changes, restart the list without
a cursor. Continue using the separate project and item revisions for edits.
When a job reports `partial`, read `refresh_progress.failures` to identify
the affected sources and copies. Other sources can still publish their
results. A failed local listing leaves its copies visible and prevents
their removal until a successful refresh.

When the local branch and worktree counts together exceed 1,024, the worker
compares two complete reads before publishing. It keeps the original job
through a restart and allows one more read if the inventory changes.

If Git times out while listing local branches or copies, the worker checks
the source again and repeats both reads once on the same job. You can keep
the page open. The previous inventory stays visible throughout. A timeout
cannot count as a matching read or reset the comparison after a change.

A second timeout, repeated change, incomplete listing or exceeded limit
leaves that clone's last verified inventory in place. Check the source
error after the job finishes and use Retry once the cause is resolved.
No branch or checkout needs to be removed to retry a transient failure.

Each copy's storage limit applies to its own files and associated outputs.
The worker checks the full owner, path and identity of the selected outputs.
It also checks explicit external links and unbound nested outputs. A stale
association or changed Git head leaves the affected copy unverified. A slow
Git status gets one more attempt on a later worker turn. Follow the same
job while it runs.

The installer's private edge source cache is reserved for deployment and
rollback. Refresh checks the owner, modes, exact commit and Git pointers
without running Git in the private copy or registering it as a developer
checkout. An older rollback repair kept a hard link to its generated pointer.
Refresh accepts that link only with the original pointer, the private recovery
record for this repository and commit, and the locked Git entry pointing back
to this copy. An extra or unrelated link leaves the inspection incomplete.
If Git has retired the matching metadata, the private copy stays
protected as history. Its size and cleanliness remain unknown. Only the
installer can verify the served contents. An ownership, pointer or commit
conflict leaves the observation incomplete. Check the source using the
installer, keep the copy protected and repeat the observation after repair.
Do not grant extra access, prune private copies or treat a developer's
inability to read their Git pointers as proof of absence.

Explorer reloads successful observations even when another check fails.
A partial result keeps the previous project-wide update time. Check the first
failure in `project.job.status` and the error on each affected source. Resolve
the reported access, registration or inventory problem, then choose **Retry**
or request `project.refresh` with a new `idempotency_key`. If a local branch
moves before its commit history is refreshed, update the project inventory
first and then request the history again. See the [refresh progress
fields](contract-commands.md#projectrefresh--projectjobstatus).

Independent projects take turns on the existing refresh worker. A long
history scan yields after each bounded step so another project's inventory
can appear before the scan finishes. The worker remembers where to resume
after a restart. Requests for the same project stay in order, even while
its current request is locked. Branch retirement and an explicit request
to see commits still take priority. You can keep using the original job ID
to follow progress.

## Using the Console

Choose **Projects**, then a project. **Copies** connects each branch to its local
copies. **Branches** focuses on Git history; **Show commits** loads actual commit
parents on demand. **Overview** shows source ownership and configured folders.
**Storage** separates source, build and shared Git space. **History** retains
metadata changes and lifecycle events after local paths have been removed.

The project directory above the Explorer also links to Plan, Progress, Codex
Usage, Performance, Deployments, Tests, Sketches, Decisions, and Project
glossary. These views use the same project and optional repository context as the
Explorer. Host-wide Storage, Health, Bugs, Feature requests, Agent hub, Shared
glossary, and Administration stay in the Console menu. A copied legacy link is
resolved into this project context when its exact repository or record is
authorized.

Select a branch or copy to inspect its intent, outcome, owner, next action,
linked outcome and lifecycle. Operators can edit these details within their
existing repository access. Conflicting edits preserve the draft instead of
silently overwriting another operator. Absolute paths are administrator-only;
other users see paths relative to a configured project folder.

**Review removal** inspects the exact selected copies before offering an action.
It shows local changes, ignored and untracked files, stashes, recoverable Git
history, remote preservation,
active uses, protections and estimated reclaimed space. An incomplete inspection
does not authorize deletion. Proven-safe removal needs no additional chat
approval. Possible loss requires an administrator's explicit approval of the
listed effect and observed content; a changed target invalidates that approval.
Hard protections cannot be overridden through data-loss approval.

Git can omit changes from status for files marked `skip-worktree` or
`assume-unchanged`. When the review cannot independently verify those
working files against committed contents, `masked_tracked_files` signals
possible loss. Keep the files until a fresh review establishes safety or the
administrator approves that specific loss under the current plan. Leave
the owner's index settings intact during review.

Inspection is a durable background job. Its progress reports the current phase,
Git commands run, completed copies, entries and bytes inspected. Git history
checks can advance while file counts stay unchanged. Cancelling a review
leaves the files intact. Reloading
the Console resumes the pending review. Approval binds the completed plan, and
the removal worker rechecks the exact content before deleting anything.
An otherwise clean, pushed checkout can still contain unpublished commits in
its recovery history. Those commits require the same explicit loss approval.
For linked worktrees, the review distinguishes their private history from the
shared Git history that remains available in other copies.

Checkout review can recognize a complete, independently reviewed public
bundle in any safe directory. For example, the original public sign-in
translations from commit `8a2927a` include one manifest and 47
`<locale>/auth.json` files. Moving the entire bundle keeps its relative
names and bytes intact. The verifier compares the published Git objects
and index with a trusted inventory before reading the matching blobs. It
then checks their content and every working file. A missing, extra,
changed, linked or unverified member invalidates the proof. Private paths
and unrelated `auth.json` files remain protected even when committed.
These checks apply only to reviewed checkout removal.

When an unrelated branch advances during review, you can still remove a
single linked checkout. Submit just its registered worktree ID and revision
to `project.checkout.remove.plan` from the local account that will start
the removal. Leave `atomic` unset or set it to `false`. A clean checkout
with verified recovery and no blockers can also survive another developer
adding or removing a separate worktree attached to a different branch.
This applies during review and at the final check before removal.

The worker still reads the complete bounded Git inventory. It verifies
the selected registration, directory and ancestors, private Git directory
and pointers, branch, upstream, index, files, reflog, recovery and symbolic
refs. It counts every available history root again. Losing the last copy
of a needed commit stops removal. An enclosing or nested registration,
the primary checkout, a detached, locked, missing or ambiguous worktree
and the selected branch remain part of the membership comparison.
Atomic requests, loss approvals, caller changes and older plans keep
their original roster checks. Inspect the reported change before
requesting another review. No call to prune or pause other branches is
necessary.

Independent clones still require an exact inventory match. Batches of
linked copies also check the full roster and refs. A trusted local caller
can keep a loss-free, non-atomic batch moving when an existing branch in
a retained worktree advances. During review and again before removal,
the worker verifies Git ancestry for each changed branch tip, including
its corresponding origin and tracking refs. A symbolic ref such as
`origin/HEAD` must still point to the same branch. The selected checkouts,
their private history, upstreams and recovery evidence must stay intact.

An added or removed ref, a changed lock, a rewind, a branch switch or a
different registration cannot use this exception. A plan without the
necessary proof keeps its exact comparison. The same applies to requests
involving loss, an atomic selection or a different caller. A refusal
preserves the original receipts and any existing approval deadline.

An integration branch can advance on the remote just before a developer's
fetch makes the commit available locally. For an eligible batch the worker
discards the incomplete observation and reads Git again once. It still
requires the original merge and proof of forward ancestry. Cleanup never
fetches or updates refs. If evidence remains missing, preserve the checkout.

New linked batches record the destinations of symbolic refs even when
the exact comparison applies. Redirecting a ref to another branch at the
same commit invalidates the review. Batch reviews can track up to 4096
eligible attached branches, with a total budget of 51,200 branch entries
divided across all selected checkouts. Above that bound the worker uses
the exact comparison. More than 32 distinct pairs of old and new commits
require a fresh inspection.

Reviews share capacity with tests. After a long wait, one review can use a
bounded turn for several small steps. It gives up the slot when the host pauses
work, capacity falls, or an approved checkout removal needs a turn. Tests
continue to receive turns even when many reviews are waiting.

Read the current project and checkout revisions with `project.status` and
`project.checkout.get`. Submit the exact targets to
`project.checkout.remove.plan` and follow `project.checkout.remove.plan.status`.
The response shows the current `progress.phase` and last saved step time
in `progress.last_progress_at_ms`. During a pause, `progress.wait` explains
the cause, the time spent in the current wait and what will let the review
resume. A review can yield and wait again between steps. Keep following the
same job. See [checkout review waits](storage.md#checkout-review-waits).

For trusted local requests, an unrelated edit or a delayed job can trigger
automatic revalidation. The service must verify the same caller, project
settings, memberships, copies, branches, contents, current use, recovery
evidence, retained outputs and protections. A successor plan for an unchanged
safe action keeps the original plan and deadline in the history. No delay or
revision refresh renews the user's consent for loss.

The worker checks the selected project facts again when it records the
intent to remove files. A late revision or expiry can trigger one more
comparison of the unstarted group while the worker holds its resources.
Follow the same job. Its `plan_id` stays fixed and `refreshed_plan_ids` lists
any successor plans. An intent or a completed item prevents reissuing that
group. Earlier independent items keep their original receipts.

Local requests allow independent safe groups to proceed unless the caller
sets `atomic: true`. The Console retains whole-selection review. The effective
`atomic` setting and per-target blockers describe the reviewed scope.
`requires_approval` identifies possible loss. Without current approval,
leave that group intact. Follow `project.checkout.remove.job` and inspect
every target, including held items, before reporting which copies were
removed. Never use a fresh review to bypass a changed owner or a hard hold.

On either status read, check `job.recovery` when a review fails or an item
is held. If Git registrations changed, run `project.refresh` and follow
`project.job.status`. Compare `project.status` and `project.checkout.get`
against the original project and each unresolved checkout. Check the latest
revisions, ownership and intended effects. For a new review, preserve the
requested grouping and use a new key with `project.checkout.remove.plan`.
Reusing the original key returns the original job. A new review cannot
extend a deadline or restore expired approval.

When a job removes several linked worktrees, none of the selected copies counts
as a place to recover another copy's history. Before removing the next copy,
the worker checks the full Git inventory. It accounts for an earlier removal
only when the same job recorded success and both the directory and its Git
registration are gone. A verified advance of a retained branch follows
the rule above. Any other inventory change stops that removal.

Read the reason on each item. A final refusal before removal begins
records a blocked item without a space measurement. A partial item may
have changed the filesystem. Check the directory and its Git registration
before taking further action. Free space can also change for unrelated
reasons, so it cannot establish whether a copy is gone.

The job keeps its original receipts. On each status read, `fully_removed`
and `receipt_id` also depend on current evidence for that target. The
service checks the selected checkout, its owner, artifact and path, and
reads the complete Git worktree list once per affected store for linked
copies. It does not scan unrelated repositories. A recovered folder or
a recreated Git registration prevents confirmation for that copy even
when the other removals remain confirmed.

A refresh can see a missing folder before the job records its removal.
Once the job ends, concurrent status reads record that retirement once
and reconcile only allocations with evidence of removal. An earlier scan's
removal time stays intact. Removing a linked checkout leaves its repository's
shared Git storage in place. A missing source without a receipt has an
unknown size.

Project totals keep counting a verified retirement as zero source bytes
while refreshes confirm that the path and its Git registration stay absent.
If Git lists the copy again or a directory, file or link appears at the same
path, the original receipt stays in history. A later disappearance alone
cannot establish that the replacement was removed safely.

### Checking an unconfirmed removal

If Git cannot finish checking a worktree list, or the reply is lost,
keep the original job. A start or cancellation may already have taken
effect. Do not repeat either operation to learn its outcome. With the
original project and job IDs, read `project.checkout.remove.job` once the
service can complete verification. Keep every branch until its own
`fully_removed` and matching `receipt_id` are confirmed.

If the start reply never supplied a job ID, a trusted local caller or
administrator can page through `storage.history` without an artifact filter.
Queued work can have no item receipts yet. Match the `cleanup` job by the
original `plan_id` and caller. Leave missing or ambiguous matches
unresolved. A stored item receipt alone cannot establish that its path
and Git registration are still absent.

### Build outputs in a checkout removal

Read `project.checkout.artifact.list` to see the explicit ownership links.
Review `plan.targets[].artifacts` before starting removal. Each entry gives
the storage ID, revision, kind, measured bytes when available, blockers and
one of three dispositions.

| Disposition | What happens |
| --- | --- |
| `remove` | Remove the separate rebuildable output in a project build root after checking explicit exclusive ownership. |
| `remove_with_checkout` | The checkout contains the allocation. Confirm its absence with a separate receipt. |
| `retain` | Keep this separate allocation, including shared caches. |

The worker checks the whole group before starting. An active lease, a
shared allocation inside a removal target, changed ownership, protected
data or an unapproved dependency holds that group. A similar folder name,
branch or size entry never establishes ownership. The review counts the
space occupied by nested files only once.

Match each requested removal to its entry in `job.receipts`. If a build
changes after the source was removed, inspect that exact artifact with
`storage.artifact.get` and refresh its measurement. The source can show
zero while the remaining build size is unknown. A failed, cancelled or
partial removal cannot authorize retirement of an unfinished branch.
A recreated output prevents confirmation even when its old receipt remains.

## Preserving ignored files

A trusted local caller on Linux can keep the ignored files from a linked
checkout before requesting its removal. The copy must already exist and
be independently readable. The review does not create, repair or delete it.
This option covers at most 512 ignored files and links totaling 32 MiB and
1,024 directories including the checkout root.

1. Resolve the physical repository, its execution owner, the exact checkout
   and revision, and the project's single registered build root. Check the
   Git head and all active uses. Keep primary, canonical and protected copies.
2. From the checkout root, save the complete NUL-separated output of
   `git ls-files --others --ignored --exclude-standard -z` in a private file
   outside the checkout. Review each entry before copying. Stop for credentials,
   live data, mounts, nested repositories or uncertain ownership. The only
   supported Coordinator metadata here is non-executable validation evidence
   under `.devcoordinator/agent-validation/<run>/`. Reports, traces, identity
   records and configuration or script files saved as evidence can have any
   suffix or none. Each must be a regular file with no execute bits. Protected
   names anywhere in the path still block removal, including credential, key,
   private message and repository metadata names.

   The executor manages [test logs](test-log-evidence.md) separately, both
   under `.devcoordinator/test/logs/runs/` and in the `logs/runs/` directory
   directly inside a validation run. This includes `active.lock`, output
   streams, line indexes and any partial run. A copy cannot release that
   hold. Elsewhere in a validation run the same filenames can qualify as
   ordinary reports.

   Git omits empty directories. Leave them in the checkout and out of the
   recovery copy. A validation run with an independently preserved report
   can include extra nested directories if there are no files anywhere
   below them. Each directory must belong to the registered owner and may
   carry access and default ACLs. Other extended attributes, links, mounts,
   protected names, separate empty runs and even an empty `logs/runs/` still
   block removal.
3. As the registered owner, create a new mode-0700 directory under
   `<build-root>/artifacts/checkout-recovery-<id>`. Generate the ID with
   `openssl rand -hex 16`. Keep the list and any verification reports outside
   this directory. Copy only the reviewed entries, retaining relative paths,
   ownership, permissions, extended attributes and access control lists.
   For example, with absolute paths in `list` and `copy`, use
   `rsync -aAX --no-implied-dirs --from0 --files-from="$list" -- ./ "$copy/"`.
   Compare both sets and their contents. Hard links cannot serve as independent
   copies. A supported relative symbolic link must refer to a verified regular
   file in the set and retain its exact target. Evidence cannot contain links.
4. Set `retained_ignored_copy` on that target in
   `project.checkout.remove.plan` to the 32 lowercase hexadecimal digits.
   Compare `retained_ignored.copy_id`, `files`, `bytes` and `fingerprint` with
   the review. The operation rechecks both trees and the other removal
   conditions before deleting anything. No proof grants authority to discard
   unrelated files or to renew an expired approval.

   To check the fingerprint independently, use the existing
   [SHA-256 input](../rust/control/src/storage/native/lifecycle/preserved_ignored.rs)
   through the last file or link. For each additional source directory
   including intermediate parents, append `empty-directory` and a NUL byte,
   the checkout-relative UTF-8 slash path and a NUL byte, then the source
   stat fields in the same `bind` format. Sort paths by component bytes,
   parents first. On Linux x86-64, encode device and inode as 8 bytes each,
   UID, GID and mode as 4 each, then size, change time in seconds and its
   nanosecond fraction as 8 each, all big-endian. Finalize once. With no
   additional directories the fingerprint is unchanged.
5. If `checkout_retained_copy_unverified` appears in the target's blockers,
   review could not establish a safe, complete copy. Check the other blockers,
   the full ignored set, protected names, file types and ownership privately.
   Also inspect directories omitted by Git without following links. Check
   their run, contents, mounts and attributes before requesting a new review.
   A `checkout_retained_copy_changed` receipt means the proof no longer
   matches at removal time. Keep both trees in either case. Compare them
   locally and request a new review after resolving the difference.
   After removal verify `fully_removed`, the item receipt, Git registration
   and continued readability of the independent copy. Its retention is a
   separate decision.

## Folder roles

Each project has configurable source and build roots. The agreed organization,
relative to those roots, is:

```text
<source-root>/<project>/
  repos/<repo>/primary/
  repos/<repo>/worktrees/<id>-<intent>/
  deployments/<deployment> -> <state>/deployments/<id>

<source-root>/.deployments/<project>/runtime/<id>/
  gen-<number>/
  env/
  logs/
  tmp/

<build-root>/<project>/
  builds/
  artifacts/
  scratch/
```

The primary checkout is retained and may contain valuable unfinished local
edits. Feature work belongs in separate worktrees. Current deployment sources
and the verified rollback generation are retained while they are needed.
Temporary copies have explicit ownership and a removal path; naming a directory
`scratch` does not by itself make its contents disposable.

### Managed deployment storage

The installed daemon resolves the physical repository's project membership
and its registered source root. On first apply it
creates the runtime under a root-controlled parent outside the writable
project folder. A persistent `bind,nosuid` mount at the native state path keeps
Git worktree records, working directories and saved generations valid.
The project folder contains a shortcut to that path. Two checkouts deploying
the same name can use an ID suffix to distinguish verified siblings.

The daemon saves each new boot unit under `<state>/deployments/.mount-units/`
and enables it for `local-fs.target`. An interrupted enable can be retried
by applying or starting the deployment again. The daemon checks the exact
unit, backing directory, mount ID and shortcut. It refuses to cover files
written while a mount was down or replace unrelated project entries.
Removal checks the exact owned binding, shortcut and absence of nested
mounts before stopping components and unregistering Git generations. It then
releases the daemon-created mount, verifies that the native directory beneath
it is empty, and clears the authenticated backing through its pinned directory
handle. This avoids moving the backing across mount boundaries when systemd
exposes the two directories through separate mounts on the same device. Cleanup
rechecks directory identities and refuses new nested mounts or native files.

The exact boot fragment remains until the backing and matching shortcut have
been removed. After an interruption, use the retained fragment to reapply a
pending binding before trying removal again. Detached backing
without an authenticated fragment is refused and requires separate recovery.
The final native cleanup removes only the verified empty directory. Existing
host-managed units retain their mount and empty environment directory.

Existing nonempty runtimes without a binding still require a separately
verified relocation. Repositories without a managed project root continue
using their native runtime. Isolated instances use `<state>/projects` for
their own project roots.

### Client checkout paths

Git records the physical checkout path. For a client that requires
`<attachments>/<name>/<repo>`, a dedicated `<name>` link can point to a
new private directory under the project's worktree area. Verify the link
before adding the worktree and compare the resulting Git inventory with the
project's configured folders. Keep the shared attachment directory intact.

Copies outside all configured roots appear in a separate group. Their
relative display name is the final path component. Registration preserves
ownership and history without moving the files.

## Branch lifecycle

| State | Meaning |
| --- | --- |
| Needs review | Discovered branch without a confirmed working intent. |
| Planned / Active / Paused / Blocked | Recorded working status, owner and next action. |
| Ready | Implementation is ready for its required review and integration. |
| Merged | Integration is supported by a recorded GitHub merge proof. |
| Cleanup pending | Local copies or references still need verified removal. |
| Retired | Required cleanup and remote reference retirement have receipts. |
| Abandoned | Work is intentionally discontinued; this alone does not authorize data loss. |

Create a feature branch with a clear intent, owner, outcome link and next action.
Keep that record current while work continues. Integrate new feature work through
a squash-merged pull request. Preserve the original feature head, pull request,
integration branch and resulting merge commit as evidence: the original feature
commit need not be an ancestor after a squash merge.

After integration, remove disposable local copies and their local feature refs,
then retire the GitHub feature ref. Branch retirement rechecks the local
removal evidence, including Git registrations for linked copies. A previously
verified job alone is insufficient. Remote deletion compares the observed head
atomically, so it cannot discard commits pushed after the review. Current
deployments, primary copies and active consumers remain protected. Deleting a
checkout does not complete its unfinished development outcome. Lifecycle history
remains in Coordinator; cleanup does not create whole-checkout archives or
remote archive tags.

Checkout removal distinguishes published application source from private
message history. App Router files, accompanying stylesheets and locale
catalogs must match both HEAD and the stage-zero index. A stylesheet needs
a verified route in its own directory. Catalogs must be bounded,
non-executable JSON objects with unique message identifiers and string
values. Private message records and credential fields stay protected.

Standalone `locales/messages/<locale>.json` catalogs require namespaced
identifiers. In `messages/<locale>/<module>.json` the module supplies the
namespace. A package with these modules needs a verified App Router source
or independent evidence of localization. For the latter, compare the same
module in the same package across at least two different languages. The
complete key sets must match and the decoded translations must differ.
Regional variants of a single language, reformatted copies and unrelated
packages cannot establish that proof. A lone module without a verified
route stays protected, regardless of the package name.

The verifier independently hashes the opened working files. An index
masking flag cannot hide changed bytes. Permission to traverse a source
directory never exempts untracked files or private inboxes. The native
removal operation checks the proof again before deleting the files.

The repository-root `.npmrc` has one separate narrow source classification: a
fully parsed file containing only unique `auto-install-peers` and
`strict-peer-dependencies` boolean options. Harmless ASCII whitespace and blank
lines are accepted. Comments, other directives, credentials, interpolation,
nested configs and changed working bytes retain their existing protection.
These source classifications do not grant data-loss consent or relax generic
storage and ignored-file cleanup.

## Local migration and recovery

Inventory the checkout, its Git metadata and its consumers before moving it.
A trusted local caller can prepare an exact registered legacy path with
`project.checkout.relocate.prepare`. Choose a destination under a declared
project root. Use Git's worktree move for a linked checkout, or rename an
independent checkout on the same filesystem and repair its linked worktrees.
Call `project.checkout.relocate.verify` and `project.checkout.relocate.commit`
with the returned relocation ID and fingerprint. If a move is interrupted,
replay the exact prepare request to read its current receipt before taking
another action.

For a registered historical directory whose Git marker is already missing, include
`retained_project_directory` with the observed device and inode in the prepare
request. The directory must belong to the registered account and share a filesystem
with its destination. The receipt includes `retained_data_requires_old_path`. When
it is true, keep the old pathname as the same owner's direct symlink to the new
directory. This preserves existing absolute references and embedded archived Git
material. Verify and commit the transfer to update the original checkout record.
Its files remain project data and its Git identity stays absent.

An idle linked checkout can move while a sibling checkout is in use. The
Coordinator checks the selected files, private Git metadata, checked-out commit,
leases, processes, mounts and deployment references. Moving a primary also
requires checking the shared Git directory and affected worktrees. The receipt
preserves the physical repository and checkout IDs, their history and the old
path alias.

For an affected deployment, stop the affected services through their normal
deployment operation. The Coordinator checks the stopped native bindings and
the current and rollback generations before committing any path changes.
An active binding, a mount or an absolute configuration reference that still
needs the old source keeps the move pending. After a supported move, restart
the deployment and verify readiness and rollback from its retained settings.

For a `verified_copy` receipt, copy the complete source while preserving its
ownership, permissions, modification timestamps, ACLs, extended attributes,
symlinks and internal hardlinks, then repair Git's links. Verification checks
the independent copy against immutable complete transfer evidence and retains
the entire original. Commit briefly holds both endpoints and any affected
private Git metadata in exact, root-owned mode-0700 custody directories. It
checks open processes, mapped files, mounted aliases and external hardlinks,
synchronizes the surviving copy, records the retirement phase, removes only
the pinned original entries, and publishes the destination by an atomic
no-replace rename. Registry IDs and history remain stable; native physical
identities are rebound to the verified destination.

Attached build artifacts retain their artifact, accounting and ownership IDs.
The saved source and destination manifests bind the copied directories to their
new filesystem identities; external allocations stay in place. A replaced or
unverified attached directory blocks source retirement. Copied allocation sizes
remain unknown until fresh storage validation, and cleanup still requires that
validation.

An interrupted copy commit resumes through the same receipt. Every retry
rehashes the complete protected surviving copy before removing more source.
Changed or replaced endpoints, reused old paths, incomplete process or mount
inspection, unsupported special files, nested repositories and external
hardlinks keep the remaining data protected. Completed or cancelled transfers
remove only their identity-bound staging metadata; no checkout archive is
created. Historical copy receipts without this versioned evidence remain
unavailable and never authorize source removal.
Rejected prepares remove only their own unused, identity-bound evidence. An
uncertain database response retains evidence for the exact request's idempotent
retry, so a successfully committed plan cannot lose its recovery proof.

The copy operation uses generation-bearing file handles, full process and
mount inspection, and readable ACLs and extended attributes. Run it from the
trusted local host. During shutdown, Linux can remove a process's mount
namespace before reporting that the process has exited. The Coordinator
briefly rechecks the same process within the original deadline. Inspection
of other processes can continue while one shuts down. The Coordinator
checks the pending exits together before accepting the result. A timeout,
a changed process identity or a permission error leaves the files protected.

An application can also keep working after its main thread exits. Other
threads can still use files even when the main thread lists no open handles.
Cleanup and relocation keep those files protected while use remains
unresolved. If inspection stays incomplete, check for workers still using
the files. After they finish, resume an interrupted copy with its original
receipt. The original or verified copy remains available for recovery.

Relocation waits up to two minutes for Git's complete native worktree inventory.
This observation can take tens of seconds in a repository with hundreds of
checkouts. Use the supported finite-operation wait. The inventory still has
its one-MiB output and 4096-worktree bounds; a timeout, failed command or excess
output refuses the move without accepting partial membership.

A same-filesystem rename of the complete repository can include real tracked
submodules. New version-5 receipts require an unambiguous stage-zero gitlink,
its tracked `.gitmodules` declaration, and a relative `.git` file pointing to
that submodule's exact private administration under the moving `.git/modules`
tree. The relative `core.worktree` must return to the exact declared checkout.
The complete working data and private administration, including dirty,
untracked and ignored files, objects, index, HEAD, identities and modes, are
preserved and rechecked before commit. The review is bounded to 128 initialized
modules and 16 nested levels within the existing streaming review deadline.

An independent nested repository, external or aliased Git administration,
object alternate, additional native worktree, mount or active user still
blocks the move. A separately registered nested repository also requires its
own coordinated relocation; a parent receipt cannot rewrite its identity.
Existing version-1 through version-4 receipts keep their original meaning.
This submodule support does not permit cross-device copy retirement or a
linked-checkout move whose submodule administration remains outside that move.

A linked checkout containing Git repositories created by a completed test can
use `terminal_git_fixtures` on a same-filesystem rename. Supply its exact
`run_id` and a `repositories` list. Each item names its `path` beneath
`.devcoordinator/test/current/scratch`. A clone with a local origin also
names that fixture ancestor in `origin`, relative to the same scratch root.
The retained plan, summary, report and history must identify the same terminal
run and check. Both the fixture directory and its physical `.git` directory
must have been created during that run. Each repository retains its files,
objects, index, references and access metadata.

After moving the linked checkout, repair the absolute local origin in its
existing config file in place. Recreate absolute fixture symlinks at their
original paths with the same owner, access metadata and target directory
identities at the new location. Fixed external directory links retain their
literal paths, symlink identities and target identities. Verify and commit
the prepared relocation normally. A different nested registration, external
Git administration, object alternate, active use or incomplete fixture proof
stops the relocation. Scratch and evidence survive the rename.

An owner with external module working trees can explicitly prepare a closed
version-7 group using `module_member_moves: [{old_path, new_path}, ...]`. Each
pair names an actual external working tree. The daemon derives the tracked
module graph, canonical working trees, contained common/private Git directories
and every native member independently; the supplied pairs must cover every
existing external member exactly once. An explicit empty list is valid only
for a graph with retained historical members and no existing external tree.
The common directory under `.git/modules` is administration, never a source
checkout. Copy, retained-mount and terminal-IPC composition remain refused.

The prepared receipt exposes `module_members` with permanent repository and
worktree IDs, real canonical/external paths and their role. `module_history`
retains absent members separately, including any prior registered ID. Missing
members acquire no fabricated native directory identity. Actual and historical
members appear in the owning project's checkout enumeration and history;
ordinary refresh preserves those IDs and observes the real canonical module
instead of Git's administrative main-list entry. Unmeasured storage stays
unmeasured. Existing output IDs and native artifact associations follow only
the exact verified paths; shared aliases, active leases and unknown/replaced
artifacts remain protected.

After prepare, the trusted operator durably records the exact receipt and
endpoint native identities, moves external members by no-replace same-device
rename, then moves the owner. Repair the owner and each canonical module with
Git as the captured non-root source owner. Verify requires every actual member
at its exact target with both Git pointers repaired, the complete historical
absence set unchanged, and matching bytes, index, HEAD, native identities,
mode/owner and ACL/extended attributes. One final transaction updates registry,
project accounting and aliases for the complete group. Execution and refresh
of affected module identities wait while that receipt is pending; unrelated
sources retain their normal admission.

An interrupted group never authorizes deletion. Before commit, replay the
original request to read its durable state, return only captured inodes to
their original absent endpoints, repair every original pointer, then cancel.
An owner already returned to its old path does not excuse a member left moved
or an unrepaired backlink. A committed group rolls forward. Changed parents,
reused paths, new/foreign nested repositories, late consumers, mounts or leases
retain the source and pending receipt for exact recovery. Requests without the
optional group field and all existing version-1 through version-6 receipts
retain their original serialized identities and fingerprint semantics.

New same-filesystem relocation receipts may preserve a stopped process profile
that never acquired a native unit or generation, but only after a complete
same-principal unit and slice inventory, an empty deployment cgroup, and a
verified non-root deployment input context prove native absence. A failed
diagnostic generation may be absent from disk while its saved history remains;
that row is retained and never becomes an activation or Git identity. An
unknown unit, foreign prefix, descendant, current or rollback generation,
missing input, active reader, or ambiguous schema remains protected. Existing
receipts keep their prior unloaded-unit behavior.
It also does not apply to a bind retarget, where the repository data remains
on its backing storage and the existing version-3 rules still apply.

Before a move, the Coordinator checks which deployments use the checkout,
including their retained generations, source origins, settings and running
processes. It validates the saved recipe for each affected deployment.
Incomplete settings from an unrelated deployment do not block the move.
Older pending moves with an unapplied draft still require the same deployment
and secret directories. The service unit prefix must also match when the move
relies on proof that no process was running under that prefix.

New parent-rename receipts can preserve a previously uninspected historical
checkout record whose folder contains only verified terminal governed-test data.
The folder must be absent from complete Git membership and have no native Git
identity, active owner/task, deployment reference, separate project root or
unresolved private Git administration. The move preserves its original ID,
uninspected status, complete bytes, modes and inodes, and records its path alias
in the same transaction as the parent. It does not turn that record into a
current Git checkout. Live readers, sockets, pipes, links, mounts, changed data
and ambiguous or missing receipts remain protected. The controller history
must match its summary exactly on start and finish. The executor can start
later and finish earlier. Its report and checks must fit those boundaries,
identify the planned work and agree with the retained result. Keep the
original data if either order or identity cannot be verified.

This narrow classification
supports up to 64 MiB and 16,384 ordinary entries; larger data remains intact
and refused. It applies only to an inode-preserving parent rename, with no new
cross-device retirement or bind-retarget permission. Existing receipts cannot
acquire the new history proof after preparation; unrelated external historical
paths stay unchanged.

Saved process profiles from the earlier component schema remain readable when
they have the exact known process fields and an unused `compose_file: null`.
The reader supplies only the neutral Compose option defaults introduced after
that schema, in memory. Normal stop, recovery and relocation preserve the raw
saved specification and its original component fingerprint. They do not apply
the current source or rewrite historical rows. Missing fields, mixed schema
forms and non-process options remain refused.

A stopped process deployment can keep an environment value that names its own
registered primary directory. With `preserve_stopped_source_environment`, the
same-volume move keeps the original pathname as a direct, owner-controlled
symlink to the same directory inode. This preserves application reads and writes
through that pathname. The receipt pins the saved environment declarations,
runtime bindings, and generation inputs through verification and commit.

A new same-volume receipt can distinguish a path used only by a validated test
declaration from the deployment declared in the same file. It still pins the
complete configuration bytes, saved specification, required current and rollback
generations, and the union of saved and declared Compose/environment inputs.
Actual deployment and native runtime references remain protected. A running,
unfinalized or leased test blocks preparation; a pending move fences new tests
on its exact referring roots while unrelated application services keep running.
The operator must retain the exact historical test locator with a compatible
alias after committing the move, and verify the historical reader before
retiring that locator. Unknown ownership, missing required inputs and copied
transfers remain refused. Older receipts retain the whole-file reference rule.

A physical same-filesystem rename can preserve stale Linux .NET diagnostic
sockets and debugger FIFOs in the exact `.devcoordinator/test/current/scratch`
directory. New version-6 receipts require a consistent terminal governed run,
its original plan, report and history, and complete owner-matched PID/start-tick
triplets. Log finalization must be closed and the existing run lease must be
idle; the producer must have exited. Inspection checks open descriptors,
deleted aliases, mounts and UNIX socket filesystem identities across process
and retained network namespaces. An unavailable observation blocks the move.
Legacy socket names truncated at the 107-byte Linux pathname boundary must
match the full FIFO names and the original plan's source path exactly.

The move preserves these entries, their native identities and every retained
run file. It neither starts a replacement test nor deletes scratch. Verification
repeats the live-use checks and rejects replaced endpoints. Ordinary pipes,
sockets, devices, unknown names, active producers, extra links, changed owners
and unverified run evidence retain their refusal. Version 6 also retains the
existing Git and contained-submodule checks. Existing version-1 through
version-5 receipts are unchanged; cross-device copies and bind retargets do
not gain this special-file support.

After committing a version-6 move you can move that checkout again, including
back to the original location. Read the current checkout revision, give each
move a fresh idempotency key and use the normal prepare, rename, verify and
commit sequence. A pending move still uses its own original receipt. Keep the
test plan unchanged at every step.

Each later move checks the ordered committed receipts for the same project,
repository, checkout and native directory identities. The run ID, original
plan bytes, retained run and endpoint evidence must still match. An older
version-6 receipt without a separate run identity requires its full original
fingerprint at the first new move. A return replaces the exact previous
lookup entry for the now-current location and retains all historical receipts.
A missing or ambiguous chain, a replaced directory or an unrelated destination
alias stops the move. No old path is opened to prove ownership.

New version-8 receipts cover the separate case where the normal governed-log
retention service already removed that exact terminal run. They bind the
existing completed retention job, its nonempty removed-item receipts, original
source path, permanent checkout ID and run ID. The job and item row identities,
contents and matching retired artifact locators are rechecked during prepare,
recovery, verification, commit and cancellation. Actual raw-run absence is
observed without following links; an old receipt never excuses a reappeared,
replaced or inaccessible path. Existing log-maintenance locks remain binding.

This profile can preserve either the complete runtime triplet or an exact
owner-matched debugger FIFO pair after its diagnostic socket has closed. Both
the full socket name and the measured legacy 107-byte name are checked
within the selected source. The full name must be absent. The truncated
name can also identify the exact current-run or scratch directory already
pinned for this observation. A live listener retaining either name in any
observed process or retained network namespace still blocks the move.
All original terminal-run, PID/start-time, timestamp, inode, permission,
hardlink, Git, process and mount guards remain. No pipe is removed or
recreated, no test is started, and raw-log expiry alone grants no scratch
cleanup permission. This remains a same-filesystem physical rename; copied
transfers, bind retargets and unrelated special files keep their existing
refusals. Version-6 receipts retain their original evidence encoding.

For an existing directory bind mount, preparation can return
`retarget_bind_mount`. The backing directory and its Git data stay on the
same filesystem. The Coordinator verifies the current mount and its single
root-owned fstab declaration, the physical backing directory, endpoint parents,
mount options and the absence of active users or other mounted aliases.

A service starting in a separate mount namespace can briefly mount a parent
of the checkout at another path. For a bind retarget or a move that preserves
terminal runtime IPC, the Coordinator finishes the first inspection. If that
parent mount is the only kind of conflict, it verifies the directory and
mount binding again and checks all namespaces once more. If the second
inspection still sees only extra parent mounts, the Coordinator can watch
the mount tables of up to 64 affected namespaces for at most 500 ms.
A namespace's last owner can exit without a kernel notification. After
either a change or the end of this wait, the Coordinator checks the same
directory and mount before and after one final inspection of all namespaces.
Only a complete inspection with no extra path can allow the move. The wait
never extends the original review deadline. A watch error or too many
affected namespaces blocks the move.

A changed binding, missing evidence, a direct mount of the checkout or a
mount of a file or directory inside it blocks the move immediately. If
another path remains visible, identify the service using it and let it
finish before requesting a fresh inspection. Keep the existing mounts,
data and relocation receipt intact.

Use a coordinated host maintenance window to retarget that exact existing
bind from the old path to the new project path. Preserve its source and
options, take a private copy of its original configuration, and change only
the target field. For a systemd automount, stop the old automount and mount
units, reload the generated units, and start the new ones. Inspect the old
mountpoint after unmounting; remove it with an empty-directory operation
only. Repair Git's worktree pointers with the repository's non-root owner.
Verify the move and commit the same relocation receipt. Before commit, an
interrupted change can be reversed by restoring the exact previous declaration,
mount, and Git links and then cancelling the receipt. The backing directory
remains intact throughout.

For an owned stopped Compose stack with relative bind sources, explicitly set
`allow_stopped_compose_rebind: true` on prepare. Keep the returned relocation ID
and fingerprint for every subsequent call. The supported same-filesystem path is:

1. Stop the affected deployments through their normal deployment operation.
2. Prepare the exact move with the Compose rebind opt-in.
3. Call `project.checkout.relocate.rebind` with `action: "freeze"` before moving
   files. This proves the recorded native configuration, ports, grants, finite
   execution receipts and payloads, then retains private local layer snapshots
   and immutable private Compose recipes. It does not run a service or a job.
4. Move/repair the source, then call the same operation with `action: "apply"`.
   It retains the original stopped containers and creates stopped replacements,
   pinned to the saved image/layer and existing volume/network identities.
5. Verify and commit the relocation, then start through the normal deployment
   operation. A completed finite job keeps its original execution receipt and
   is not rerun by the rebind or ordinary start.

Replaying an interrupted `apply` verifies and adopts only exact existing
replacements. To undo a pending move, return the original physical source to its
prepared old location and repair Git, call `action: "restore"`, then cancel.
Restore preserves original containers and retains a local snapshot before
retiring any unstarted replacement; it refuses a replacement that has been run.
Pending stop remains available through the exact saved native container IDs,
even while the old configuration path is absent.

Expanded private environment values stay in mode-0600 files under the existing
private runtime tree. Normal results and authority journals retain identities
and hashes. Original recovery containers and layer snapshots remain retained
after commit; rebinding never deletes their data or named volumes. They require
separate exact-target retirement after their data is no longer needed.
`deployment.remove` without data deletion can retire the live replacement while
retaining that recovery data. An explicitly data-deleting removal is refused
while this exact recovery obligation remains; completing recovery retirement
and reviewing the persistent volume targets is its prerequisite.

The first path supports one native container per declared service, project-owned
local volumes/networks, exact Docker built-in `none`/`bridge` networking, and
exclusive anonymous volumes declared by the immutable image. It refuses active
or conflicting ownership, outside bind sources, scaled services, device or
container-shared namespaces, and Compose secrets/config mount types requiring
another preservation contract. Changed volume/network declarations require
explicit reconciliation; static endpoint IP assignments also require their own
network handoff. Cross-device support must provide a qualified copied
target and payload proof to the rebind gate; it cannot skip inode checks.

A stopped process deployment may keep an unapplied draft in its source tree.
For an inode-preserving move, relocation records the saved applied recipe and
generation separately from the valid draft and its inputs. The applied process
bindings, selected and rollback data, saved environment identity/content, ports,
grants and source bytes must remain unchanged. Migration does not apply the
draft, start a stopped service or change its desired state. A later explicit
start still uses the saved recipe; applying the draft remains a separate action.

This proof also permits a stopped process profile with no selected generation
and no native binding. An explicit owner stop can acknowledge a process that
failed before receiving its first binding only after matching native units are
absent and its deployment cgroup is empty. Failed diagnostics and history remain
available. A live or unrecorded native unit is refused rather than stopped under
an inferred identity.

Unapplied-draft support is limited to same-volume process moves. Cross-device
copying, missing or unknown required historical inputs, affected private runtime
input locations, unsupported component kinds and absolute references to the old
source keep the move refused. An unavailable historical saved specification is
never reconstructed from the current draft. Earlier relocation receipts retain
their original input contract.

## Authority and credentials

Project ownership, branch descriptions, lifecycle, jobs and receipts live in
Coordinator's database. Agents should use these operations rather than maintain
a separate spreadsheet or Markdown completion ledger. Existing deployment
access grants remain the authorization boundary: viewers inspect, operators
edit and request proven-safe cleanup, and administrators approve potential loss
and retire remote refs.

GitHub uses a private Coordinator-managed credential. The Console never receives
it and does not require users to connect a personal OAuth account. See
[GitHub adapter](project-explorer-github.md) for credential placement, permissions,
freshness and squash-merge proof requirements.
