# Tracked storage cleanup

Storage inventory separates data that is safe to remove from data that is in
use, protected, awaiting observation, or needs ownership review. Every artifact
has a concrete reason. An old timestamp or stopped deployment is never enough
to authorize deletion. Current declarations protect their resources even when
their services are stopped.

## Managed Cargo builds

Use a separate directory for each Cargo target, directly under `builds` in
the project's registered build root. Keep sources, logs, published binaries,
databases and retained evidence outside that target. For other repositories'
governed jobs, use the following producer inside the normal execution plan.
DevCoordinator2 continues to build and validate itself directly.

```bash
devcoordinator2-tooling cargo --repository-id "$REPOSITORY_ID" \
  --target-dir "$BUILD_ROOT/builds/check-$RUN_ID" --purpose one_off -- test --locked
```

The command also accepts `CARGO_TARGET_DIR` or Cargo's own `--target-dir`.
All supplied paths must agree. Use an existing, real `builds` parent.
A new managed target must be empty. Only use `one_off` when successful
completion means nothing in the target needs to be saved. If another step
will copy or run a binary later, retain the output through that step.

| Producer state | Earliest automatic retirement |
| --- | --- |
| Running | Protected by a renewable 15-minute lease |
| Successful `one_off` | After exit and a fresh safety check |
| Failed or interrupted | 12 hours from failure or lease expiry |
| Successful `reusable` (default) | 24 inactive hours |
| Successful `release` | Retained until explicitly superseded, then 12 inactive hours |

An expired lease only makes the target eligible for inspection. For a registered
Cargo build, the worker can verify up to four million entries across the tree.
It counts every name, including each hard link. A single directory still has a
one-million-name limit. The ordinary tree limit is also one million entries.
If the worker reports `directory_entry_limit`, it could not verify the whole
target and leaves it in place. The last recorded size may be out of date.

After publishing a replacement and retaining all required evidence, supersede
the previous target explicitly. This keeps independent platforms and release
lines separate.

```bash
devcoordinator2-tooling cargo --repository-id "$REPOSITORY_ID" \
  --target-dir "$BUILD_ROOT/builds/previous-release" --purpose release --supersede
```

Other trusted producers can send `storage.build` with `repository_id`, absolute
`path`, a unique 32-hex-digit `run_id`, `purpose` and `action`. Send `begin`
before starting the process. Renew with `renew` before expiry, then send
`succeeded` or `failed` for the same run. Use `superseded` for a retained
release. Registration and lease changes commit together. The returned
artifact ID works with `storage.artifact.get` and `storage.history`.

If the Coordinator refuses a managed build, the Cargo wrapper writes a JSON
error on stderr. A refused `begin` means Cargo never started. Check
`error.action`, `code`, `reason`, `waitable` and `retryable`. Only known
reasons are shown. A verified storage conflict includes `operation` and
`job_id`. Follow that job through `storage.job.status` until it finishes,
then verify the same target and ownership before retrying. A later refusal
to record the result does not mean Cargo needs to run again. Check
`storage.artifact.get` and `storage.history` first. The wrapper never
forwards client stderr, paths, or raw diagnostic details from a refusal.

As a fallback, every five minutes Coordinator checks the direct children of
unambiguous project build directories for Cargo cache markers and standard
profile contents. For a build root shared by multiple repositories, use
the reserved target name `cargo--<repository_id>--<name>` to identify a
registered owner, for example `CARGO_TARGET_DIR="$BUILD_ROOT/builds/cargo--${REPOSITORY_ID}--checks"`.
Names with this prefix must match the registration, even in a single-source
project. Missing or conflicting ownership prevents automatic adoption.
A bare Cargo invocation has no confirmed finish event.
Its debug cache receives the reusable policy, and a release is held for
explicit supersession. This fallback excludes mixed roots, paths outside
the configured project, and conflicting registrations. Use the producer for
cross-compilation targets or nonstandard layouts. Never declare a mixed
parent directory disposable.

The same storage worker queues individual measurements and cleanup plans
independently of global discovery. A disabled automatic policy still prevents
automatic deletion. Current consumers, leases, protected metadata, live
deployments, mount checks and hard-link validation apply at removal.
A failed observation leaves the target in place and is retried after backoff.

## Capacity and discovery health

Run `devcoordinator2 call storage.capacity` to see live used and available
bytes per project build filesystem, fresh and expired inventory, pending
scans, coverage gaps, and recent failed or partial jobs. Each filesystem is
counted once. The estimate subtracts fresh, distinct measurements from
filesystem usage. It includes unrelated and unmeasured files as well as
filesystem overhead. It is not a deletion estimate. Overcount is reported
separately. A global scan is overdue after one hour and stale after two.

At 75% utilization the worker checks eligible builds every 30 seconds instead
of every minute. At 85%, or below a 2 TB reserve on filesystems of at least
8 TB, it checks every 10 seconds and prioritizes larger obsolete targets on
the affected filesystem. Pressure increases the batch size from four to
twelve or twenty-four. These are scheduling thresholds. Free space depends
on how much data can safely expire. No threshold overrides a safety check
or shortens an active lease.

## Inspect and remove

Discover operations with `devcoordinator2 operations --prefix storage.` and
inspect one input using `devcoordinator2 schema <operation>`. Invoke all operations
through `devcoordinator2 call <operation> --params JSON` or `--params-file FILE`.
Start with the exact tracked identity. Prefer `storage.revalidate` when an
eligible known worktree or adopted rebuildable directory needs a new observation.
Use `storage.scan` for discovery or when targeted observation is insufficient.
Supply an `idempotency_key` and follow the returned `job_id` through
`storage.job.status` and `event.wait`. Discovery runs through bounded maintenance
workers. `storage.inventory` supports project, filesystem, kind, safety and name
filters with bounded offset pagination. `storage.artifact.get` exposes one
artifact's safety, ownership, size, last use and dependencies.

Use `storage.history` to read the original jobs and their per-item receipts,
including after removal. Omit `artifact_id` for all jobs. An artifact filter
matches retained receipts, so the artifact need not be in the current inventory.
Several matching steps in one job still return one job with all its receipts.
The newest jobs appear first. The default page contains up to 20 jobs.

To continue, keep the same filter and limit and pass `next_before_ms` back
as `before_ms`. If the response also includes `next_before_job_id`, pass it
as `before_job_id` on that next request. This includes jobs created in the
same millisecond that would otherwise fall between pages. Drop the companion
when the next response omits it. Stop when `next_before_ms` is null.

History uses a receipt index for one artifact and a chronological index for
the unfiltered list. A six-second database budget covers connection waits,
statement preparation and execution. This leaves time to return a diagnostic
within the ordinary ten-second client timeout. Keep the last complete page
on a retryable failure. Retry only the same `storage.history` read, with the
original filter, cursor and limit. A failed read says nothing about whether
a cleanup succeeded. Never resubmit the cleanup to fetch its result.

Scans and targeted checks share capacity with tests. On a busy host a
single long test can outlast many short inspection steps. Ready observations
can share one slot after waiting 15 seconds. The broker grants up to 128
observations during the same eight-second window (two seconds on a
single-slot host). These limits govern starting another step. A probe
already running can take longer. Each step still goes through the maintenance
scheduler. Delayed retries wait for their saved deadline. Waiting tests get
a turn before another extended window. Urgent removals, overdue checkout
reviews and reduced capacity can interrupt the window. Each job keeps
its ID. No turn extends a plan, a lease or approval for loss.

Use `test.capacity.get` for the current queue and `event.wait` to follow
the job while other work continues. A long gap between steps can mean the
worker is waiting for capacity. A targeted check has no scan counters.
Read its terminal receipts before relying on an observation. Starting
another scan during that wait adds work to the same queue.

During a running scan, `storage.job.status` includes `scan_progress`.
Check `phase`, `steps_completed` and `last_success_at_ms` to see which work
is advancing. A step is one bounded batch. Its size varies with the work.
`retry_reason` reports ownership contention or a temporary database outage
until another step succeeds. These counters restart with the worker attempt.
Keep following the same job ID after a restart. The worker visits untouched
source checkouts first, then interrupted checkouts starting with the one
least recently attempted, then the oldest completed observations. Starting
a checkout leaves a private scheduling hint even before the first page.
For older scans the first saved page can provide that hint. An interrupted
checkout still needs a fresh walk. A hint or partial page never counts as
completed coverage or authorizes cleanup.

The worker groups up to 128 directory stamps in a page, subject to a byte
limit. Artifact pages keep their separate limit of 32 records. A large
directory walk can therefore advance farther per step without raising the
limit on artifact records. After publishing the result, the worker records
completion before reclaiming private checkpoint pages in small batches.

The worker checks the repository and checkout registration, Git revision,
index and working state, directory identities and tracked paths before
reusing a completed source observation. It remeasures generated directories
and directories in a partially scanned storage root. Rewriting a file there
and restoring its size and modification time still forces a fresh observation.
For a linked checkout the worker can retain the historical size and Git
history assessment without repeating the full walk. It keeps the original
verification time and checks current consumers, processes and mounts for
items that could become eligible for removal.

Missing, changed or expired evidence requires a new observation. A change
during discovery can leave a `source_changed_during_discovery` gap. If a
long scan outlives earlier observations, `source_observation_stale` warns
that coverage is incomplete. Use targeted revalidation for an eligible item
or follow the next scan. Cleanup still checks current ownership, activity,
content and recoverability. Resuming a scan cannot renew a cleanup plan
or extend consent.

Stopped and failed deployments can still own current and rollback generations.
Removing a source declaration alone keeps those selected generations protected.
Verified deployment removal requests a fresh inventory and build checks.
Other owners, pins, leases and data protections remain in effect.

`storage.protection.set` changes an explicit pin using `artifact_id`,
`expected_revision` and `protected`. Removing a pin never overrides current use,
leases, required backups or missing observations.

### Protect a build during use

Use `storage.lease.set` before using a tracked build. Check the returned
artifact IDs and expiry and renew while the files are needed. Release the
lease with `storage.lease.release` when you finish. One renewal can cover at
most a day. Waiting for the artifact and existing lease records does not
consume the requested duration. A slow commit or delayed reply can still
outlast a short lease. If the lease has expired or the service reports
a record or clock conflict, check the selection and current protection
again before requesting a fresh grant.

A new lease or an extension that keeps all active targets protected through
at least their current expiry can proceed during a verified read-only
revalidation. A change that removes coverage, including an early release,
may have to wait. Cleanup claims still exclude lease changes. A lease
that takes effect before a cleanup claim keeps the
artifact and related paths out of cleanup. A concurrent pin stays in force.
An older read can finish with `artifact_changed` or `active_lease`.
It cannot establish permission to remove the protected build.

For a busy storage claim, follow the job ID in the wait option for
`storage.job.status`. It identifies the actual holder, which might be
checking an alias or a related path. A job that completed nearby in time
may be unrelated. No lease change was applied. If the response cannot
confirm a live owner, inspect the artifact and reconcile its recorded
claim. Do not cancel another job or release protections to get past it.
After the holder finishes, verify the original selection again. Obtain
fresh protection for the same resources only if still needed.

### Prepare a cleanup plan

Prepare exact targets with `storage.cleanup.plan` and its `artifact_ids` array.
Ordinary authorized source edits and file removal use the normal repository
workflow. This API manages tracked artifacts and their dependencies.

Local requests default to independent groups. Consumers and their dependencies
stay together. Set `atomic: true` to require the whole selection to pass review
together. Existing edge clients that omit the option retain whole-selection
behavior. Inspect the effective `atomic` flag, each item's `blockers` and
`requires_revalidation`. A ready partial plan can proceed with an independent
group while another is held. A blocker on a coupled item holds its group.
Atomic review cannot undo an operation already completed before an unexpected
failure or cancellation.

The Console requests an atomic review for the whole selection. A reservation
can start after the list loads. In that case the list and the details panel
both show which item is in use, and deletion stays disabled. Other members
of the same selection explain why they must wait. Clearing the selection
clears group restrictions but keeps the reservation visible. Once the work
ends, a fresh check can confirm the item is safe again. An older response
or a plan for a different selection cannot clear the warning.

Set `include_persistent_data` only when existing authorization covers permanent
data. Review every returned consumer, mount, directory and blocking reason, then
call `storage.cleanup.start` with `plan_id` and `idempotency_key`. Repeating the
same key returns the original job. Follow its events and retain its terminal
receipt. `storage.job.cancel` prevents subsequent steps and does not undo
completed removals. A cancelled cleanup keeps each completed item receipt and
records a cancellation for every remaining item. The terminal state and those
receipts are saved together, including when a worker starts during cancellation
or the service restarts. Running discovery checks cancellation before each batch and
releases its execution slot between batches so queued cleanup can advance during
a long scan.

A service stop pauses cleanup. The worker checks for shutdown between groups,
during safety checks and before recording a new removal intent. It discards
an interrupted safety check. An operation already admitted can finish and
save its receipt. If a crash left an intent without a receipt, the same job
keeps its resource claim across another stop until recovery can reconcile it.
After restart, follow the original job with `storage.job.status`. Completed
items keep their receipts and an explicit cancellation still applies. Restart
preserves the original review groups, including an atomic selection. It never
extends loss consent or reissues a partially executed group.

Temporary contention with another cleanup, revalidation or database operation
can defer an unstarted group. The same job can finish independent groups,
release its slot and resume through normal admission. Follow the original
job. It retains completed receipts and rechecks the remaining targets before
acting. An active consumer, pin, lease or changed target still holds removal.

Plans have a five-minute lifetime. The worker gives time-sensitive removals
an opportunity to run before expiry. For a delayed disposable action it can
issue a successor plan only after revalidating the authorized selection,
dependencies and current safety evidence. The job preserves the original
`plan_id` and reports `refreshed_plan_ids` when a successor was needed.
Existing loss consent never extends to a replacement plan. Check each receipt
and its reason before claiming removal or counting recovered space. A hold
can require a new observation, recovery evidence or explicit consent for
changed consequences. Keep protected or unverified resources in place.

For a Git worktree, `worktree_index_review_required` means the index
inspection is incomplete or a flag can hide tracked changes. Use
`project.checkout.remove.plan` for the registered copy where available.
If the owner verifies the files and clears the flags as part of normal
development, revalidate the worktree. A clean status alone cannot establish
that these files are recoverable.

When one source worktree or adopted rebuildable directory needs fresh checks, an administrator can call
`storage.revalidate` with `artifact_id`, `expected_revision`, and
`idempotency_key`. It returns a durable `revalidate` job observed through the
same job status, events, cancellation and history operations. The daemon reads
fresh ownership and live-use context after capacity admission, takes new Docker
mount observations, measures the target without following links, and repeats
its source, activity and safety checks before saving only that target.
Successful receipts have status `revalidated`; unsafe or incomplete probes have
status `blocked` and leave the bound target unverified. A newer observation or
mutation prevents an older refresh from changing that target, even when its
public revision did not change. Restarted jobs repeat their probes.

For some failed revalidations, `storage.job.status` also returns `recovery`
with current guidance for the reported error. A nonretryable result needs a
fresh check or decision before another request. A successful `storage.history`
read preserves the original job and receipts without attaching current
guidance. Read errors can carry separate guidance for fetching the page.

The same status read can explain a failed checkout review and a failed or
partially completed cleanup. Read every receipt. The optional guidance
identifies one recognized hold and a next step, such as inspecting a busy
artifact with `storage.artifact.get`. It never restarts the job. Where a new
plan is appropriate, keep the same grouping and options, omit completed
items and review the current state of the remaining targets and dependencies.
Keep protected resources in place. If the stored request and plan cannot
establish which operation was attempted, the original result remains
available without a suggested action. See [checkout removal](project-explorer.md)
for changed Git registrations.

If a review returns `process_inventory_incomplete`, the Coordinator could
not verify whether a process still uses the files. A worker can keep a file
open after its main thread exits. The review checks pending exits together
within the original deadline. Keep the affected files in place. Check for
active workers and confirm that process information is readable. After
the cause clears, check the original receipts and submit a fresh review
for the remaining items. An expired approval for data loss stays expired.

Before the first unlink, a checkout can still fail its final Git check.
The item is then blocked. No filesystem space change is attributed to it,
even if another process freed space during the check. A failure once removal
has begun can leave a partial item. Inspect its directory, Git registration
and receipt before continuing. Successful siblings retain their own results.

Revalidation supports existing directory-backed source worktrees and explicitly
adopted rebuildable direct children of configured storage roots. For a neutral
root, its `unknown` directory classification stays unchanged: the existing
`cleanup_owned` disposal decision must supply the rebuildable effect and exact
repository owner. The registered root identity, membership and aliases must
still match. Unknown unowned directories, credentials, Git metadata, special
files, external hard links, mounts, live consumers, pins and leases retain their
normal safety refusals. Unrelated directories are neither traversed nor updated.

### Checkout review waits

Follow the original job through `project.checkout.remove.plan.status`.
Read `progress.phase` alongside `entries_hashed`, `bytes_hashed` and
`git_commands`. The worker checks owners when it starts and again after
reading contents. During `checking_owners` and `rechecking_owners`, the file
counters can stay still. The last saved step time is `last_progress_at_ms`
in Unix milliseconds. It can be absent before work begins or on an older job.

While the review waits, `progress.wait.reason` identifies the delay and
`resumes_when` describes what will let it continue. `elapsed_ms` measures
the current wait. A new turn starts a new measurement. Polling does not
count as progress. The wait disappears once the worker resumes or finishes.

| Reason | What will let the review continue |
| --- | --- |
| `worker_dispatch`, `queue_order`, `maintenance_queue` | The storage worker picks up the request, the scheduler grants a turn or a maintenance worker begins the next step. |
| `configured_capacity`, `local_capacity` | A slot opens or available capacity grows. |
| `resource_pressure` | The existing CPU or memory pressure pause clears. |
| `quiet_job`, `reserved_cores` | A quiet run finishes or a starting job releases its CPU reservation. |
| `maintenance_retry`, `shutdown` | The worker retries the step or recovers the job after restart. |

A temporary conflict can occur after the worker finishes reading a
checkout, even while saving progress. Keep following the same review
during `maintenance_retry`. The worker can repeat checks for the current
target. A completed file count alone does not mean the review succeeded.
Wait for the job to finish and inspect the plan for each target before
requesting removal. A retry leaves approval deadlines unchanged.

Reviews keep every ownership, deployment, protection and lease record.
For a verified selection the worker probes Git in its repositories and
those with enclosing or nested registered paths, including linked copies
outside the main repository. Uncertain ownership uses the full inventory.
Removal still requires fresh checks of the selected copies and active uses.

### Configured output inside a Git checkout

A configured root can sit inside a linked checkout. Discovery and removal
must agree on the closest owner. The registered worktree paths, native
directories, Git membership, primary repository and common directory must
still agree. The index and committed tree can each protect source. An ignored
inner path can still be tracked by an enclosing checkout. A closer unknown
repository, a moved registration or missing ownership evidence holds the
item. These checks also apply when the observation is recent.

For a hold, retain the receipt and look up its exact `artifact_id` using
`storage.artifact.get`. If a legacy observation lacks the checkout proof,
`configured_checkout_revalidation_required` calls for a full
`storage.revalidate` with the current revision and a new key. Check that the
decision still covers the same directory, content and owner before making a
new plan. A refresh grants no disposal rights. For `git_owner_unknown` or
changed membership, compare `storage.roots.list` with the current registration.
After a move, observe the confirmed scope again and evaluate it separately.
For `tracked_source` leave the directory in place. Do not edit the index to
make the item eligible.

### Link and activity checks

For these adopted generated directories, multiply-linked files may be observed
only when a complete bounded walk proves that every native link is named inside
the same target. The proof verifies directory entries, file identities, link counts and
metadata. It rejects open descriptors or mapped files even through a deleted
external name. Ordinary measurements keep their existing multiply-linked
classification. Removal holds one shared file open across all its unlinks,
then verifies the remaining tree. Missing observations or more than one
million entries block the proof.

Ordinary cleanup repeats the closed-link and live-use checks before removal and
checks each remaining native link count around its own unlink operations. A new
external link, replaced entry or live reader blocks cleanup; a ready plan alone
does not authorize those changed inputs. The independently retained destination
is not part of the selected original and is never removed by that plan.
The saved observation time comes from the final fresh safety checks, and an
older in-flight repository scan cannot overwrite the target's new receipt.
It preserves disposal authorization only for the same native identity, grants
no ownership, deletes nothing and queues no cleanup. Prepare and start an
ordinary cleanup plan separately after checking the refreshed artifact. Neither
observation lifetimes nor cleanup-plan expiry are extended. Repeating a request
with the same key recovers its original job even after that job changed the
artifact revision; reusing the key for different input is rejected.

Selecting a directory also lists known nested directories affected by that
removal. Their protection and ownership checks still apply. Aliases and nested
data contribute to the planned space only once; each tracked identity retains
its own result even when one containing-directory removal handles them together.

## Older Next.js build registrations

A standard `.next` directory may have been approved for disposal before the
scanner could verify its build manifest. A scan or targeted revalidation can
carry that approval forward only for the same repository, checkout, directory,
aliases and file observations. This also applies while local configuration
changes prevent the scanner from identifying the build. Restoring a file's
original modification time or bytes cannot prove that the file stayed
unchanged. Older registrations without the directory evidence need fresh
review before the approval can transfer. A scan never extends the original
cleanup deadline.

For `next_build_inputs_changed`, keep the output in place and verify the
source, configuration and generated files without discarding local changes.
Submit `storage.scan` with the `repository_id` and a fresh `idempotency_key`.
Wait for the job and check the exact output with `storage.artifact.get`.
If ownership is unknown, register the current output only after confirming
that its disposal is authorized. Use `storage.register` with `artifact_id`,
the current `expected_revision`, the matching `repository_id`,
`effect: "rebuildable"` and the actual `reason`. Call `storage.revalidate`
with the returned revision and a fresh key. Check the receipt and all remaining
protections before preparing a new cleanup plan.

### When registration is slow or the reply is missing

The service gives `storage.register` seven seconds from dispatch to finish
its checks, including queue and lock waits. It probes the owner and overlapping
checkouts, including nested and enclosing repositories. It retains the full
registry for identity checks. Before commit it checks the exact observation,
resource, owner, retained paths, leases and other protections under lock.
Failed checks roll back the registration and its audit entry together.

The service reserves time for the response inside the ordinary ten-second
transport window. An eight-second response cutoff can leave the result
unconfirmed, as can a connection failure during commit. Follow
`inspect-registration` and read `storage.artifact.get` for the same ID.
Compare ownership, revision and protection reasons with the original request.
Keep the prior decision. Never replay a registration to discover its result.
If registration is still needed, verify the current output and authority
before making a new decision. Continue independent work.

Two equivalent requests from the same actor can see the same approval.
The service checks the complete normalized request, current authority,
latest decision, revision and observation sequence before returning it
without another write. A changed record requires a new inspection.

## Legacy Docker ownership

Observed deployments remain read-only through ordinary deployment controls.
For an independently verified retired group, call `storage.legacy_register` with `deployment_id`, `expected_inventory_revision` and `reason`.
The reason records the existing disposal authorization. Registration refreshes
native safety evidence for all known members and grants cleanup ownership as
one transaction; it does not recreate or adopt the deployment as an application.
New or unrecorded consumers must be resolved by discovery before removal.

If a container disappears between listing and inspection, the daemon discards
the partial inventory. It retries the entire inventory once only when Docker
identifies each missing container by its full ID and the new list confirms
the same removals. The second inspection includes every new consumer. A missing
or changed cleanup target, an incomplete result or another race blocks cleanup.
The retry never repeats a removal command.

The cleanup graph removes stopped container consumers, retires matching bind
and automount entries, removes Docker volumes, then removes their backing
directories. Docker forbids removing a volume still referenced by a container
([Docker reference](https://docs.docker.com/reference/cli/docker/volume/rm/)).
An automount must also be stopped, or later access can activate its mount again
([systemd reference](https://www.freedesktop.org/software/systemd/man/latest/systemd.automount.html)).

The daemon retains private resource definitions and mount-configuration recovery
metadata; it does not make another large copy of data declared disposable.
The native maintenance helper accepts persisted job and artifact identities,
verifies its installed source/binary manifest and the running cleanup plan,
preserves unrelated configuration, and rejects a changed configuration. It
does not broaden the ordinary daemon's filesystem sandbox.

## Policies, roots and recovery

The local Docker builder uses the Engine's structured cache inventory and
exact-ID removal API, including on hosts whose Buildx version lacks JSON
formatting. Active and shared records remain blocked. Raw build descriptions
are private because they can contain command arguments. Remote builder
endpoints require a provider and are reported as unavailable. Root acceptance
uses a separate Docker daemon and a private network namespace for these checks.

Global defaults are three inactive days for build outputs, dependencies and
caches, and fourteen for other unused disposable resources. Use `storage.policy.get` or `storage.policy.set` for global settings; include
`repository_id` for a project override. Unknown past activity starts at the
first verified observation. Current use and leases extend the inactivity
baseline. Hourly discovery and relevant lifecycle events refresh the inventory;
eligibility deadlines trigger another observation before automatic deletion.
Inventory keeps each candidate's earliest actual observation timestamp, including
cached dependencies and measurements continued across batches. Later fresh
observations do not inherit the scan's start time, and finishing an older
observation never refreshes it. Inventory expires after two missed
hourly discovery intervals. This accommodates long host scans without extending
the five-minute lifetime of a prepared cleanup plan. Failed provider observations
immediately block affected records. Removal still verifies current dependencies,
identity and activity; new volume data written after planning prevents removal.
Unused volumes and images retain verified ownership from their managed labels
or earlier recorded consumers while their exact identities still match. Volume
history also binds the backing inode. Removing the final container does not
erase that evidence. Unknown ownership remains blocked after the inactivity
deadline. Current image declarations are resolved through Docker, including
short IDs, and checked again immediately before removal. Completed cleanup
refreshes discovery when it releases another resource's final reference.
Discovery and state changes carry a persistent sequence. A slow earlier scan
cannot restore removed inventory or overwrite newer use, protection or failed
safety checks, including across a daemon restart.

`storage.roots.set` declares a directory containing
generated outputs, dependency caches, backups or unrecognized data. Roots bind
the actual directory identity; links and replacements require fresh review.
Unrecognized directories are visible but blocked until `storage.register`
records verified ownership and disposal intent. Canonical sources, credentials,
chat history and the authoritative Coordinator database remain protected.
Generated directories containing recognized credential or chat metadata are
blocked even when the directory was explicitly declared as rebuildable. The
check examines names rather than secret contents; public examples such as
`.env.example` remain eligible. Verified backup copies retain their own
recovery-generation policy.

Git worktree enumeration retains at most one MiB per output stream, independently
of the metrics helper's 64 KiB default. Truncated inventories remain unavailable.
Worktrees need an explicit disposal declaration, no current owner/runtime use,
a clean Git state, no unique commits and a verified remote baseline. Backup
cleanup preserves at least two verified generations per recovery lineage plus
explicit pins. Generic backup roots contain `backup-manifest.json` with a
`lineage`, `created_at_ms`, and nonempty `files` entries naming relative `file`
paths and their `sha256` digests. Native installation snapshots use their
existing database verification. Missing or damaged evidence never counts toward
the required recovery floor.

Register native installation backups only at the exact configured state
directory's `cutover` child, with root kind `backup`. Its direct finalized
generations use the recorded database hash and read-only SQLite verification;
unfinished transactions, extra files or directories, aliases and changed root
identities remain blocked. Cleanup removes only the native snapshot files and
keeps the authority directory and all other state descendants protected.

Governed test evidence remains under its existing age/depth retention service.
Storage protection and active leases, required release/review evidence and open
feedback references prevent expiry. Manual evidence removal uses that same
retention engine and leaves a compact cleanup receipt.

For a checkout with declared test output, keep the controller's recorded
start and finish for age and history checks. Verify that execution falls
within that interval and check times fall within execution. The same
distinction applies to separately reviewed scratch directories and expired
database descriptors. Only the existing interrupted database cleanup case
can use an unfinished snapshot here. It still needs its exact independent
review, proof of absence and explicit loss approval. A timing match alone
never authorizes removal.

Receipts distinguish removed, blocked and partly removed items. A persisted
intent allows the daemon to reconcile exact absence after a restart without
deleting a replacement. Space readings report what was actually observed on
the affected filesystem; concurrent writes and unmeasured resources remain
explicit. Inventory size alone is not proof of reclaimed space.
