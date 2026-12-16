# Deployment failure diagnostics

Trusted local agents covered by recorded standing owner authority may repair
Coordinator defects blocking approved development without another conversational
authorization. Follow `security-assumptions.md` and the repository's reviewed
non-self-hosting workflow. Mandatory host/tool controls still apply.

Deployment actions wait for their finite runtime operations rather than expiring
at the ten-second ordinary-read deadline. Closing a client does not cancel an
accepted deployment. Inspect `deployment status` before retrying; a retry is a new
attempt, not a way to recover the first client's response.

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
