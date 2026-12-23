# Deployment failure diagnostics

Trusted local agents covered by recorded standing owner authority may repair
Coordinator defects blocking approved development without another conversational
authorization. Follow `security-assumptions.md` and the repository's reviewed
non-self-hosting workflow. Mandatory host/tool controls still apply.

Deployment actions wait for their finite runtime operations rather than expiring
at the ten-second ordinary-read deadline. Closing a client does not cancel an
accepted deployment. Inspect `deployment status` before retrying; a retry is a new
attempt, not a way to recover the first client's response.

## Check the live generation during startup or rollback

If the checkout is large or storage is busy, read the runtime directly by
its exact deployment ID. The resulting generation, route and component
state come from the selected deployment. This request skips source freshness.

```sh
devcoordinator2 call deployment.status --params '{"deployment_id":"<id>","runtime_only":true}'
```

Ordinary status still checks current source. If that check takes more than
two seconds, status returns the runtime with `readiness.source_check_limit`
set to `timed_out`. A skipped, busy, interrupted or unavailable check leaves
source freshness unknown and readiness false. For a full comparison, use
a future UTC deadline long enough for the checkout. Check whether
`status.readiness.source_state` is `current` or `changed_since_apply`.

```sh
devcoordinator2 call deployment.wait --params '{"deployment_id":"<id>","state":"source_checked","deadline_at":"<RFC3339 deadline>"}'
```

Use the `ready` wait for proof that the current source is running and all
readiness checks pass. An `applied` or `route_acknowledged` wait checks the
runtime alone and can finish while the source check is still unavailable.

Compose build/start output is retained in the existing private build log, with
generation and component separators. Ordinary errors point to this surface rather
than embedding build output. Read only the needed bounded portion:

```sh
devcoordinator2 call deployment.logs --params '{"deployment_id":"<id>","component":"build","tail_lines":200}'
```

The log includes stdout and stderr even when the build fails, times out, or the
client disconnects. It is mode 0600 and uses the existing nofollow file boundary.
Rollback preserves the prior working generation but does not replace a new
component failure with its obsolete error. A missing component from the failed
candidate does not prevent reading the build log.

Earlier Compose output that was never retained cannot be reconstructed. After
diagnosis, an authorized retry captures fresh evidence; this does not by itself
prove the application's release scope complete.

## Process startup history

Process logs retain an exact deployment, component, generation and startup
attempt identity. Read a generation first to discover its newest attempt and
the bounded retained identities:

```sh
devcoordinator2 call deployment.logs --params '{"deployment_id":"<id>","component":"api","generation":395,"tail_lines":200}'
```

Add the returned `process_log.attempt` as `attempt` to read that exact startup
again. Attempt numbers increase across the component, including recovery and
daemon restarts; they are never positional backup numbers. A systemd restart
within one submitted startup continues appending to that startup's log.

`process_log.state` is `available`, `empty`, `unavailable` or `legacy`. An empty
new startup stays empty. A missing or expired exact identity returns
`unavailable` with an empty tail; it never returns another generation or
attempt. Generation selectors remain usable after a component is removed.
Container, Compose and build logs do not support process attempt selectors.

Retention keeps eight generations and eight identified startups per generation
for each component. Starting an older generation preserves its new startup
within that same bound. The response lists retained identities and limits;
expired bytes cannot be reconstructed. Existing generation logs remain readable
with unknown attempt identity. Only a request without selectors may read an
older component-only log, whose generation and attempt are both reported as
unknown. Previously rotated legacy files retain their original names until
their generation expires; those names are not asserted to be startup identities.

Explicit clean-commit candidates run from a retained detached checkout, even
when the deployment's declared source is `worktree`. Editing the candidate
directory cannot change process restart or rollback source. Status and delivery
qualification still compare the recorded candidate origin, so later candidate
edits correctly require a new apply. Ordinary worktree applies continue using
the developer's live source directory.

If a process declares `persistent_paths`, a detached checkout would resolve
those paths in a different directory, even at the same commit.
`deployment.preflight` reports `configuration_conflict` for each affected
process. Direct `deployment.apply` enforces the same check before replacing
the running generation. Both commands inspect the saved deployment and the
candidate, so removing the declaration in the candidate cannot bypass the check.

For a worktree deployment, apply the declared worktree without a candidate
to keep using its data. To use frozen releases, first migrate the data to
storage independent of the checkout and verify an ordinary apply with that
configuration. Managed PostgreSQL and named Docker volumes remain eligible.

## A saved site takes time to respond after restart

Check `deployment status` and use `deployment wait` for `ready`. A process
can accept connections before its HTTP endpoint or database is ready.
Recovery allows one HTTP request per pass, up to five seconds or the
configured timeout, whichever is shorter. A pass has ten seconds per site.
The next pass can retry without changing the domain, port or saved data.

PostgreSQL must answer two fresh checks in succession within five seconds.
The Coordinator checks the owner's original container, loopback mapping
and lease before and after the probes. It uses the host PostgreSQL client
without a password. If that client is missing at the first check, both
checks run in the same saved container. A restart during the checks
invalidates the pair. A running database with an unfinished check is
checked again even if the web process stayed up.

If recovery stalls, inspect the declared health path, database startup
and the recorded route withdrawal reason. Verify the original URL after
the route is acknowledged. Preserve a stopped component's saved intent.

## Docker and PostgreSQL bridge failures

Before retrying a Docker or PostgreSQL deployment, run `deployment preflight`.
The Coordinator checks Docker's `bridge` network and the host interface it is
configured to use before it creates or starts a container. If that interface is
missing, the result contains `docker_network_unavailable` and explains the
host-repair boundary. `deployment status` repeats the blocker in readiness, so
an agent can inspect a degraded deployment without guessing from an old
component error.

Do not retry `apply`, `start`, or `restart` while that blocker is present. Use
the authorized host maintenance path to restore the Docker bridge, then rerun
preflight and verify `deployment status` plus `health containers`. The
Coordinator deliberately does not recreate `docker0` or restart Docker on its
own because those actions can affect unrelated containers. Known Docker
`veth`/bridge failures from disposable test runs are reduced to the same
secret-free diagnostic; the run still records its exact cleanup result.

Decisions: `DC2-2026-09-07-TRUSTED-AGENT-REPAIR-AUTHORITY`,
`DC2-2026-09-07-RETAIN-COMPOSE-FAILURES`, and
`docker-network-preflight-20261004`.

Installer activation selects a fresh transaction directory by default. Recovery
requires the explicit unfinished transaction returned for that installation;
completed transactions and mismatched backups or installation identities are
refused before services change. Ordinary daemon or route errors are not grounds
for restoring a historical database. Installation fences cover the Unix socket
and sandbox bridge, and accepted requests drain before backup.

## Preserve a legacy detached first apply

Only a trusted local operator may authorize this narrow recovery, under
`DC2-2026-09-07-TRUSTED-AGENT-REPAIR-AUTHORITY`. Ordinary `Owner::New`, host and
incomplete-mount removal rules remain unchanged. This recovery requires one
stopped private worktree deployment with one Compose worker, one static Compose
file, exactly one failed first-generation receipt and no source origins, no
persistent stores, native resources, leases, relocation, mount or open consumers,
and an empty unmounted native directory. It preserves unknown backing bytes
without inspecting or claiming them.

Both deployment generation pointers must be null. Exactly one `generations`
row must exist for this deployment: `number = 1`, `state = 'failed'`, `dirty = 0`,
and `path` exactly the registered worktree, with `commit_hash` and `fingerprint`
matching the review. The canonical registered-source helper must verify the
physical repository/worktree identity and its non-root execution owner; the
existing Git snapshot helper must prove that the current worktree is clean and
its HEAD equals the reviewed failed-generation commit. The stopped component may
have no generation marker, or retain `1` with the exact deterministic Compose
project binding for this deployment and component.

A missing generation row, an additional generation, any other number or state, a dirty
or changed checkout, a different path, a missing or changed commit/fingerprint,
a component generation of `0` or `2` and above, a missing or different binding
for residual `1`, or any source origin refuses recovery. The retained generation
path is the source worktree and is excluded from generation deletion; this
recovery never removes or changes it and never admits a non-worktree generation
path. These checks are repeated before and after each preservation rename.

Project membership is resolved by the recorded physical repository ID, not a
logical source alias or a path prefix, and must identify exactly one managed
project matching the review. The private deployment may declare a finite Compose
service, a TTL and a timeout; these fields do not authorize any additional
resource or relax the ownership and consumer checks.

The operator reviews the old installed source, removed-unit lifecycle evidence,
EXDEV evidence, current database identities and filesystem pins, then installs:

- `<state_dir>/deployments/.legacy-removal/<deployment_id>.json`: root:root,
  mode `0600`, single-link regular file, at most 64 KiB.
- The same basename with `.sha256`: root:root `0600`, single-link regular file,
  exactly 64 lowercase SHA-256 characters plus LF, hashing the exact JSON bytes.

The existing state/deployments parents must be root-controlled; the operator
creates `.legacy-removal` as root:root `0700`. Every path is opened without
following symlinks. The daemon creates no request, backing, mount recipe or unit.
Keep both request files unchanged as private proof; never include log bodies,
credentials or payload contents. Missing or unsupported facts require renewed
operator review, not a force flag.

The authoritative v1 disk schema is `Request`, `Evidence`, and `Pin` in
`rust/control/src/deployments/project_runtime/legacy.rs`. All fields are required,
including explicit `target: null` for directories; unknown or duplicate fields
are refused. The request has these fields:

```text
version: 1
project_id, repository_id, worktree_id, deployment_id, name, component: exact state identities
source_revision: full lowercase 40-hex recovery daemon source stamp
deployment_spec_sha256: SHA-256 of exact saved spec_json text returned by state
evidence: {
   failed_source_revision: full lowercase 40-hex reviewed old installed daemon revision,
   failed_generation_commit: exact lowercase 40-hex generations.commit_hash string,
   failed_generation_fingerprint: exact lowercase 24-hex generations.fingerprint string,
   mount_unit: deterministic expected mount-unit name,
   mount_unit_sha256: SHA-256 of the deterministic EXPECTED derived recipe,
   removed_unit_lifecycle_sha256: SHA-256 of operator-reviewed historical evidence,
   exdev_sha256: SHA-256 of operator-reviewed failed-removal evidence
}
parents: [Pin, ...]
native, backing, shortcut: Pin
Pin: {path, uid, gid, mode, device, inode, birth_seconds, birth_nanoseconds, target}
```

`source_revision` binds this request to the running recovery implementation
(`SOURCE_COMMIT`); it identifies the recovery daemon rather than the application
checkout. `failed_source_revision` identifies the reviewed old daemon source.
The two required failed-generation strings are directly under `evidence` in the
same v1 request. Copy them exactly from the retained failed receipt: the commit
also binds the current application HEAD, and the fingerprint is the stored
24-character value, not a SHA-256 digest or a newly calculated replacement.
Existing recovery history is not rewritten. No authentic historical unit bytes
or digest are asserted:
`mount_unit_sha256` means only the expected recipe derived from that source,
which must also exactly match the current deterministic recipe. The historical
evidence hashes record the operator's review; the daemon does not open journals,
logs or detached payloads and does not infer backing ownership from those hashes.

`Pin.mode` is the full numeric Linux `st_mode`, including file type, not a
permission string. Each pin must match its actual current mode, owner/group,
device/inode and Linux statx birth time exactly; unsupported birth times refuse
recovery. `target` is the exact absolute native path for the shortcut symlink and
null for directories. `parents` contains the deduplicated union of all ancestors
of native/backing/shortcut (starting with their parents), plus the worktree
itself and all its ancestors, including `/`. Use exactly ascending Rust
`PathBuf::Ord` order (`BTreeSet<PathBuf>::into_iter()`), not a separate string
sort; no duplicates or omissions, maximum 128 entries. Paths use canonical lexical
spelling (no repeated separators, dot segments or trailing separator except `/`). Protected native/backing parents must be root-owned with
no group/world write bits. Caller-owned project/worktree/lookup parents retain
their observed modes; nothing is chmodded. Request modes above are mandatory.

Invoke the existing `deployment.remove` with **only** the exact `deployment_id`
and `delete_data: false` through the trusted local transport. Name/path selectors
and edge/public callers cannot activate this recovery. The existing per-deployment
mutation guard covers re-resolution, review, consumer checks and both renames.

Let `H` be the request digest. Backing is atomically renamed within its own parent
to `.dc2-preserved-<deployment_id>-<H>`; the exact symlink is then renamed within
its own parent to `.dc2-quarantined-<deployment_id>-<H>` without following it.
Both renames refuse collisions, retain identity handles, revalidate and fsync
parents. The native entry is not changed by preservation. Ordinary removal is
then reverified; complete native absence avoids opening Compose interpolation
inputs, and native cleanup uses only identity-checked `rmdir`, never recursive
backing cleanup. All ordinary application/mount checks continue to fail closed.

After interruption, repeat the same exact-ID keep-data request with unchanged
review files. Replay accepts the initial pair, backing-preserved/link-original,
or both-preserved identities; it never replaces a collision or repairs reversed
order. Both-preserved plus absent native also permits finishing ordinary removal
after its empty-directory cleanup. Any other missing/replaced identity, new
native content, mount, consumer, changed source stamp or review fails closed.
Keep the review and preserved entries after success. This mechanism neither
adopts, deletes nor restores their contents; further disposition requires a
separate reviewed design.

## Retire a superseded process

`deployment.list` labels managed state as `recorded`. An earlier successful
apply can still say `running` after the process has exited. Inspect
`deployment.status` for the live component and confirm the exact application
handover. A failed component alone never authorizes retirement.

For a stopped predecessor use local `deployment.remove` with the exact
`deployment_id`, `delete_data` set to false and a `retire_superseded` object.
Set `expected_generation` to the predecessor's only current generation.
Set `successor_deployment_id` and `successor_generation` to the final serving
owner. Omit name and path selectors. Both must be private single-process
worktree deployments of the same registered repository and non-root owner,
with the same component name, distinct verified worktrees and exact unit
bindings. The predecessor needs a stopped component, an empty process group,
no live unit and no rollback or retained consumer. The successor must be
healthy with a running process owned by its registered user. This request
never stops either process.

If an older keep-data removal already detached the mount and failed with
`EXDEV`, the trusted local operator must also install the private JSON and
digest described in [legacy preservation](#preserve-a-legacy-detached-first-apply).
Use the same file protections, parent and entry pins, source revision,
deployment specification digest and historical evidence. Use version 2
for a process without declared persistent paths. For one retained private
file, follow the version 3 procedure below. In both process versions,
`evidence.failed_generation_commit` and
`evidence.failed_generation_fingerprint` identify the successful generation
whose **removal** failed. Its registered checkout must remain clean at that
commit. Version 1 remains limited to the failed first Compose apply.

Both process versions require a top-level `handover` object. Its
`predecessor_generation` must match `expected_generation`. Its `successors`
array contains one to sixteen distinct owners in handover order. Each entry
has the exact `deployment_id`, current `generation`, 40-character lowercase
Git `commit` and `transition_sha256`, the lowercase SHA-256 digest of the
operator-reviewed evidence that the previous owner exited and this successor
served. The last entry must match both successor fields in the request. The
daemon checks every retained generation under mutation guards and rechecks
the final serving process. The operator reviews historical handover evidence
privately. Keep application records, packages and plans out of the request.

The same collision-safe preservation renames retain the backing directory
and shortcut. Keep them and the review files. A successful retirement clears
only the former deployment's runtime records, keeps release evidence, stores
a receipt and requests storage rediscovery. Repeating the exact completed
request returns `removed=false`. A new deployment reusing the old ID blocks
replay. Recheck the serving successor and refreshed storage inventory before
planning any separate cache cleanup.

### Preserve a declared private file during handover

Use version 3 only for a detached process with one private file in its
registered checkout. The former deployment and every successor must
declare the same repository-relative path in `persistent_paths`, with a
distinct file in each checkout. Verify that every intermediate owner has
stopped. The final successor must still be serving under its recorded
account. Check that the predecessor's file has no consumer. A previous
successful deployment or an old status report cannot prove this.

Each file must be ignored and untracked in Git, a regular file with one
link, mode `0600`, and the checkout owner's user and group IDs. The owner
must belong to the checkout group. Use the existing owner and group for
the checkout and each directory along the path. Each must grant the
owner read, write and search access. A world-writable directory, sticky
or setuid bit, link, nested mount or changed identity stops recovery.
An inherited setgid directory is supported. Exclude paths containing
`.git` or `.devcoordinator`. Review the access lists privately for any
unexpected writers. Leave modes and access lists intact.

Keep the process handover fields above. Set `version` to `3` and include
`deployment_spec_sha256` for every entry in `handover.successors`, computed
from the exact saved specification text for that generation. Include the
predecessor file's ancestors in the same sorted, deduplicated `parents`
list. Add one top-level object with the following fields.

```text
persistent_file: {
    pin: Pin,
    observed_after_seconds,
    size: bytes,
    mtime_seconds, mtime_nanoseconds,
    ctime_seconds, ctime_nanoseconds
}
```

Use the predecessor's absolute file identity for the pin, including the
full mode and `target: null`. Use the integer modification and change time
components from the same observation. No file contents or digest of the
file's contents belongs in the review.

Immediately before inspecting the file, record the current whole Unix
second minus one as `observed_after_seconds`. Check that it is positive
and at least two seconds greater than `ctime_seconds`. If the file changed
too recently, wait until this condition holds and repeat the inspection
with a new timestamp. Never adjust a timestamp in an existing review.
Both sealed files must be created at or after the recorded second.
This keeps a write in the same filesystem clock tick as the observation
from being mistaken for unchanged data.

A changed file, deployment, handover or daemon revision requires a
fresh inspection. Preserve any
earlier proof and its digest separately. Never edit a sealed review or
reuse it for a different source revision.

Retirement records the preserved file in the same transaction that
removes the old deployment records. Its protection survives a replay,
a later deployment with the same ID and a temporarily missing file.
Verify that the original file and its parents remain protected, that the
successor is still healthy and that the release receipts still match.
Independent caches outside that path remain subject to the normal checks.
