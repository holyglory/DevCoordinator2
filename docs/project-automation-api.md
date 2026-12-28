# Review and delivery evidence API

These protocol-v3 operations retain review decisions and qualified delivery
receipts in PostgreSQL. Coordinator owns review policies, schedules, windows,
reminder generation, escalation, and completion receipts. Native runtimes supply
generic alarms and wakeups; other clients receive Coordinator agent messages.
A delivered or acknowledged reminder does not complete a review. Runtime-owned
implementation delivery alarms remain separate from review schedules.

## Repository message delivery

Use `agent.message.poll` with `repository_id`. Each pass begins without
`after_id`. The server clamps `limit` to 1–100. Pages contain pending messages
in ascending creation time, with bytewise `message_id` breaking ties. Times are
compared as instants, including offsets and fractional seconds. An extra matching
row sets `has_more`. If true, pass the final row's `message_id` as the exclusive
`after_id` in the same repository. Even an acknowledged or resolved row still
locates its page boundary. An unknown, malformed or foreign cursor returns
`params_invalid`. Check the repository, restart the pass and deduplicate by ID.

A pass reads a changing queue. New arrivals can sort before a previous cursor.
Start the next pass from the beginning. Automatic tool attachments contain only
a bounded subset of review reminders. They do not replace polling. An inactive,
transferred or completed review drops out of pending delivery.

A live `claimed_by` reserves a message for that actor. An expired claim appears
unclaimed. Use `agent.message.claim` with the repository and message IDs for a
ten-minute claim and `agent.message.ack` with the same IDs while that claim
remains yours. Both return the message changed by that operation. On contention
or a stale reminder, reread the queue and the governing review policy. Only a
validated `review.record` completes a review. Preserve the underlying Plan task
and receipt history regardless of message delivery.

## Caller work context

An optional `client.work` is exactly this versioned snake_case envelope:

```json
{"version":1,"native_project_id":"native-clock-hash","thread_id":"thread-id","turn_id":"turn-id","operation_id":"operation-id","workstream_id":"implementation","outcome_id":"outcome-id","experiment_ref":"review-id@2"}
```

Only `version`, `native_project_id` and `thread_id` are required. The remaining
fields are optional/null. Version must be 1, required identifiers nonempty,
individual strings at most 256 UTF-8 bytes, and the complete envelope at most
2 KiB. Unknown fields/versions, control characters and malformed values are
not accepted as attribution. Identifiers only: no headers, commands, private
paths, credentials or content. `native_project_id` is the caller's clock key,
not the Coordinator repository ID; the server still resolves real repository,
run, source snapshot and caller UID independently.

The CLI reads this object automatically from `DEVCOORDINATOR_WORK_CONTEXT`.
It keeps `--client` unchanged and uses `thread_id` as the default client session.
An explicit matching `--session` retains attribution; a different explicit
session omits the work context instead of assigning the run to the wrong task.
The CLI sets adjacent `client.work_source` to `environment`. Direct protocol
metadata defaults to source `request`. Provenance is informational, not proof
of identity or authority. Malformed environment/metadata is omitted, with a
fixed `work_context_invalid`, `work_context_too_large` or
`work_context_session_conflict` diagnostic. Neither diagnostics nor warnings
echo the raw value, and attribution failure never cancels an otherwise valid
command. Request identity assertions still require the kernel-authenticated
edge UID; context never grants access, redirects a repository or changes argv.

Run summaries, history and retained run evidence store optional
`work: {context, source, diagnostic}` with the exact accepted context. Unknown
attribution has `context:null` and a diagnostic when supplied metadata failed;
old records omit `work`. Active, terminal and interrupted/recovered receipts
preserve the original attribution. Existing count/2-MiB receipt bounds retain
whole newest records rather than truncate identifiers. The existing trusted
local/administrator run-reading boundary is unchanged.
Context-bearing `test.history` pages also stay within a 12-KiB row-body budget
and return the last included run ID in `next_before` for forward progress.

`review.prepare` exposes these run cross-references as `evidence[].work`, beside
the real run reference, source/configuration identities and measured run timing.
Evidence pages also retain a 12-KiB body budget and return `next_offset` rather
than truncate a context. Missing work context is explicit coverage. A supplied
operation/outcome/experiment ID is a join key, not a fabricated allocation of
repository-wide tokens or elapsed time. Canonical task-usage gaps remain until
the accounting source actually supplies that attribution.

The canonical usage reader accepts exactly database versions 4 through 8 with
taxonomy 1. Migration `0006_work_bindings.sql` adds work bindings; version 7
adds prospective outcome attribution; version 8 adds activity declarations.
The version 8 addition leaves existing measurement tables and queries unchanged.
Unknown later versions remain unavailable, never zero usage. The configured
Codex executable must also support its collector's database version when it
resolves repository identities.
These bindings remain in the canonical collector; Coordinator adds no usage
mirror; its review scheduler reads the canonical collector through bounded APIs.

## Parent integration: exact read-only receipts

`devcoordinator2 call review.receipt --params '{"reference":"RECORD_ID@REVISION"}'` calls
`review.receipt` with `{"reference":"RECORD_ID@REVISION"}`; MCP uses
`call_operation` with the same dotted operation name and parameters.
It returns the exact permanent revision, never an alias for the newest revision.
Require envelope `ok: true`, `data.completed: true`, and matching
`data.record.repositoryId`, `data.record.workstreamId` and review window
`data.record.windowStartMs` / `windowEndMs`. `data.reference` is the immutable
reference returned by `review.record`; do not substitute a decision ID or a
caller-written statement. `data.record.projectId` equals `repositoryId`.

`devcoordinator2 call release.evidence --params '{"reference":"RECEIPT_ID"}'` calls
`release.evidence` with `{"reference":"RECEIPT_ID"}`; MCP uses `call_operation`.
Require envelope `ok: true`, `data.qualified: true`, matching
`data.repository_id`, `data.target`, and expected `data.source_sha256`.
`data.verified_at_ms` is the actual retained delivery observation timestamp;
it equals `data.delivered_at_ms`, not the later receipt/lookup time.
`data.checked_at_ms` is when Coordinator checked the retained evidence.
Pending receipts have `qualified: false`, `verified_at_ms: null` and
`delivered_at_ms: null`. They cannot reset a delivery clock. The full
`qualification` enum is `qualified | pending_external_evidence`.

These lookups use only authority-database receipts and do not probe the network,
recompute usage, materialize artifacts or require an installed daemon self-test.
The usual live client uses the configured socket; isolated tests use a candidate
control plane and disposable database. Missing references return typed errors.
Previously qualified evidence describes an actual past verification, not a
claim that an external URL or a retention-limited artifact is available forever.

### Web deployment observations

`release.deliver_evidence` also accepts `kind: "web-deployment"`. A website is
not represented as a registry package or downloaded application artifact. Its
passing governed route check retains the actual returned HTML and a version-1
verification file with `observation: "web_route_passed"`. `file` identifies that
HTML inside the retained artifact; `observed_sha256` hashes the complete returned
body. `checked_at_ms` is the actual response observation time inside the passing
run, never the later receipt creation time. Checks must exercise the intended
application route and assert its expected content, not substitute a login or
health page. Normal rendered-interaction requirements remain applicable.

The verification file adds `deployment: {deployment_id, generation_number,
http_status, content_type}`. Qualification requires HTTP 200 HTML, a current
running generation in the same repository and an observation after that
generation was created. Coordinator recomputes the applied deployment fingerprint
from its recorded specification, commit/dirty state and the retained run's source
digest. Different source or configuration, another generation, a stopped
deployment and foreign ownership cannot qualify.

`access` is the actual observed route: either the deployment's owned HTTPS origin
or its exact assigned HTTP loopback port. An existing protected public-domain
route remains protected when a trusted local check uses loopback; qualification
does not publish a private deployment or alter access policy. Other origins,
ports, credentials, query strings and fragments are refused. The service validates
retained evidence and owned routing metadata; it does not perform network requests.

Use `devcoordinator2 call release.deliver_evidence --params-file request.json`
with a new planned/requested release and the real retained catalog identities.
Read its qualified receipt with
`devcoordinator2 call release.evidence --params '{"reference":"RECEIPT_ID"}'`.
Native delivery clocks consume that receipt. A legacy `release.deliver`
metadata record is not silently upgraded; new qualification requires retained
verification evidence. Existing
artifact, registry-package and local-executable contracts are unchanged.

### Native Console observations

The Coordinator's own Console is served by its repository-owned edge and
installer, not a managed deployment. Use `kind: "native-console"` with a real
passing `run-local` self-validation artifact. This keeps verification outside
the installed daemon; the installed service only reads the retained proof and
records the qualified receipt.

The version-1 verification document uses `observation: "web_route_passed"`,
the actual HTTPS Console root as `access`, and the retained response HTML as
`file`. In place of `deployment`, it includes:

```json
{"native_console":{"daemon_source_commit":"RUNNING_DAEMON_COMMIT","assets_sha256":"SERVED_CONSOLE_TREE_DIGEST","http_status":200,"content_type":"text/html; charset=utf-8"}}
```

Use the running daemon's `ping` source commit, not a candidate binary stamp.
Qualification requires the evidence checkout to be the running binary's build
source root, the current source digest to match the retained run, the observed
body to match that source's `console/index.html`, and access to be exactly
`https://console.<configured base domain>/`. Login pages, foreign roots, source
changes, wrong daemon versions, non-HTML/error responses and metadata borrowed
from other delivery kinds are rejected. Custom edge Console host overrides
are not supported by this receipt kind. Existing authentication is unchanged.

`assets_sha256` binds the scripts and catalogs as well as the HTML. The native
collector downloads every tracked static file type served by the edge under
`console/`, checks its bytes, and
hashes the sorted repository-relative path, byte count and file SHA-256. The
server recomputes that digest from its source tree. Identical HTML pointing at
different scripts or translations cannot qualify. The domain prefix is
`devcoordinator2-console-assets-v1` followed by a NUL byte; every path, decimal
byte count and lowercase file hash is followed by a NUL byte.

A source checkout or compiled stamp by itself is insufficient: the passing run,
retained file hashes, actual response timestamp, and full verification contract
remain required. Rendered interaction checks still establish advertised behavior;
matching the index alone does not prove that buttons work or text is translated.

### Private projects opened in place

Use `kind: "local-project"` for an authorized **save** and two subsequent
opens of a private project on the owner's Linux host. The
save changes files. Use this only for an intended, authorized change with
the owner's compatible product or trusted native adapter. A read-only
inspection cannot qualify. Keep the product data, names and local paths out
of evidence, logs, the worktree and the repository configuration.

The non-root user who registered the repository creates a mode-0600
`$HOME/.config/devcoordinator2/local-project/book.json` outside the worktree.
Here `book` is the target, a lowercase letter followed by up to 63 lowercase
letters, digits or hyphens. Replace the illustrative paths and release ID.

```json
{
  "version": 1,
  "release_id": "RELEASE_ID",
  "source_root": "/absolute/registered/worktree",
  "project": "/absolute/private/project",
  "client": "/absolute/trusted/product-adapter",
  "limitations": ["owner-only", "in-place", "no-transfer", "requires-local-client"]
}
```

Use absolute paths without symlinks. The project is an owner-only directory
separate from the checkout, client and profile. All profiles accept source files, hidden
entries, binaries and executables. They measure names and bytes without
interpreting the project files. Only the trusted client is launched. The
owner must trust both the client and the project for the intended operation,
including any code the product itself may run when opening the project.
All profiles refuse links, special files, mount crossings, set-ID files,
foreign owners and files writable by other users. The
client must be an executable native Linux binary owned by the user or root
with no set-ID or group/other write bits. Run the check as that same user.

To check a project before saving, run `devcoordinator2 local-project preflight --target book`
from the registered checkout as the owner. It checks the profile, executable,
directories, working files and any applicable Git identities. It returns the
counts of working files and bytes (including transient files), the total size
of Git pack files and their indexes, the number of linked projects and
effective limits. Add `--format human` for a readable report. Preflight
always reports `qualified: false` on success. It never starts the product,
saves files or issues a delivery receipt. It cannot predict changes the
product will make during a save. Errors identify the phase and a bounded
reason. Paths, raw system errors and client output stay private.

The owner may add a `limits` object to any profile. Omitted fields use these defaults.

```json
{
  "limits": {
    "max_files": 4096,
    "max_bytes": 1073741824,
    "max_pack_bytes": 268435456,
    "client_timeout_seconds": 60,
    "recheck_timeout_seconds": 60
  }
}
```

Use positive integers up to 262,144 files, 64 GiB of working data,
2 GiB of Git packs and their indexes, and 900 seconds for each timeout.
These file and byte budgets cover the primary project and all authorized
children together. Each working directory tree may contain up to 8,192
entries or twice `max_files`, whichever is larger. The pack budget also
limits each Git decoding buffer. Leave room for memory used by both.
The client timeout applies to each operation. The recheck timeout bounds the
delivery challenge. Set the release check timeout to cover all three
operations plus independent measurements. Increase a budget only after
checking available memory and time on this host. An overrun prevents
qualification. If the save already ran, inspect the project before retrying.

Version 1 measures every regular file, including all of a repository's
metadata if present. Choose it for any directory whose files stay stable
after save. It has no Git format requirements or transient exclusions.

For a versioned design, keep the same fields and limitations, set
`"version": 2` and add a required `runtime_files` array to the private
profile. For example, an adapter whose only temporary files are a session
log and a layout cache can use the following fields.

```json
{
  "version": 2,
  "runtime_files": [".local/session.log", ".cache/layout.bin"]
}
```

Use an empty list when no files may vary. Each name is a literal relative
file path anywhere in the project outside the root `.git/` directory.
Only these untracked files and their parent
directories may come and go between measurements. Globs, directory grants,
duplicates and overlapping paths are invalid. The verifier still checks
ownership, file type and limits. A tracked file cannot be transient.
All other working files count, including files covered by ignore rules.
Adding, removing or changing any of them after the save invalidates the proof.

The adapter must validate all state that affects the saved product during
each operation. For example, include a saved variant in the measurement even
when the Git commit stays the same. Never list required inputs as transient,
remove metadata or substitute an export. References outside the measured
directory require an explicit owner declaration in version 3.

Version 2 supports a real `.git` directory, including standard sample hooks
and `info/exclude`. A root `.gitignore` is optional. It checks an attached
local branch, a v2 index, mode 100644 and 100755 entries
and SHA-1 Git objects in loose or packed form. It reconstructs the complete tree
from the working files and compares the index, objects and commit. It never
runs Git or follows settings from the repository. Use a simple init config.
Identity and signing preferences may be present, including a signing key
name, format and commit or tag signing switch. Program settings are refused.
The reader supports packed branch refs, tags, and signed commit headers.
It binds the commit including its signature bytes without authenticating a
signer or launching a signing program. Linked worktrees, submodules, active hooks,
alternates, unexplained metadata, unmerged changes and
index flags that hide edits are unsupported. One optional
`.git/<name>-workspace.json` may hold the adapter's JSON object or pair
of objects. Its exact identity and contents stay bound to the project.
The adapter must verify the registration itself. The observer never uses
paths from it. Keep the profile within 8 KiB, the registration and Git
config within 64 KiB each, the current commit within 1 MiB and the Git
inventory within 65,536 entries or three times `max_files`, whichever is larger.
Paths within the project can have up to
32 components and 1,024 bytes. Names in the JSON profile must be UTF-8.

For a versioned design with independent working state or links, use
version 3. Keep the version 2 fields and add the expected lowercase SHA-256
of the installed executable as `client_sha256` plus an ordered `children`
array. An empty array describes a standalone design. A pin is optional in
versions 1 and 2. A mismatched pin always stops before client launch.

```json
{
  "version": 3,
  "runtime_files": [".local/session.lock"],
  "client_sha256": "REPLACE_WITH_64_LOWERCASE_HEX_DIGITS",
  "children": [
    { "project": "/absolute/private/part" },
    { "project": "/absolute/private/assembly", "runtime_files": [".cache/view"] }
  ]
}
```

Only the owner profile authorizes child directories. A child without
`runtime_files` uses the version 1 file measurement. Providing the list,
even an empty one, selects version 2. Each of up to 16 child directories
must be private, distinct and disjoint from the other inputs and checkout.
The verifier never follows a project reference automatically. The adapter
must check each actual reference against the corresponding open directory
and reject missing, extra or substituted references. Treat every child
as read-only apart from its declared temporary files. Save the primary
design only. A changed child invalidates the proof.

For any profile, use a check like the following.

```toml
schema = 2
[test.book]
[[test.book.check]]
name = "owner-open"
tier = "release"
command = ["/absolute/devcoordinator2", "local-project", "observe", "--target", "book", "--output", "public-proof"]
retained_artifacts = [{ name = "book-proof", path = "public-proof", max_bytes = 65536 }]
```

Use a full, current release run, with a direct uncached work check at the
worktree root and no selection, retry or reused evidence. Use the same
installed binary as the daemon. A preparation step in the same graph can
create the ignored output directory and its only initial file,
`completion.json`. Bind the complete inventory to the current source, the
configuration if supplied, and a product capability with state `real_e2e`
and evidence reference `run/<current run ID>/owner-open`. The executor
provides `DEVCOORDINATOR_RUN_ID`. Keep the retained directory separate from
all private data. Preserve any previous evidence in its original run.

The verifier launches the client with an empty environment, directory
descriptor 3 for the project and one JSON request on standard input.
Each of `save`, `open` and `cold_open` uses a new process and challenge.
The client must perform the product's actual operation, return a single
JSON object on standard output within the profile timeout and exit successfully.
The response is limited to 1,024 bytes. The client must stay in the check's
process group and stop and reap all its helpers before exiting. The observer
refuses to proceed to the next open if a helper survives. The executor
terminates the check's group on failure or cancellation.
Both opens must verify the same saved result without rewriting it.

- Input fields are `version` (1, 2 or 3, matching the profile), `phase` and `challenge` (64 lowercase hex
  characters). Return `version`, `phase`, the client's numeric `pid`,
  `generation_sha256` and `response_sha256`.
- Hash the bytes of `devcoordinator2-project-v1` and a NUL, then every
  regular file in ascending relative-path byte order. Use the original
  Linux filename bytes without Unicode conversion. For each file hash
  its path byte length (u32 big-endian), path bytes, content length
  (u64 big-endian) and contents. For version 1, encode this SHA-256 digest
  as lowercase hex to obtain the generation.
- For version 2, use the same file hash over **all working files** including
  untracked or ignored files. Exclude only the root Git directory and the
  named transient files. A client using only `git ls-files` must include
  the remaining working files too. If the client omits any, the check fails.
  Hash `devcoordinator2-project-v2`, NUL, the lowercase 40-character commit
  ID, NUL and the raw 32-byte file digest. The lowercase hex SHA-256 of
  these bytes is the generation. Counts cover the same working files.
  An empty commit or a change only to ignore rules cannot prove a save.
- Version 3 requests also include `children`, an array of numeric versions
  (1 or 2) in profile order. Child descriptors start at 4 in that order.
  At every phase, independently compute and return the following three
  SHA-256 digests as lowercase hex. Use raw 32-byte digests when hashing
  digests together.
  - `saved_source_sha256` hashes `devcoordinator2-saved-source-v3`, NUL
    and the primary project's lowercase 40-character commit ID.
  - `working_sha256` is the primary version 2 working file hash before
    combining it with the commit ID.
  - `children_sha256` hashes `devcoordinator2-children-v3`, NUL, then for
    each child its version as one byte followed by its generation digest.
  - The generation hashes `devcoordinator2-project-v3`, NUL, then those
    three digests in the order above. Each operation and the live delivery
    check must agree. File counts cover the complete measured set.
- Hash `devcoordinator2-open-v1`, `devcoordinator2-open-v2` or `devcoordinator2-open-v3` according to
  the version, NUL, phase, NUL, the challenge and the
  generation hex as consecutive UTF-8 bytes for the response digest.
  The verifier independently measures the project, binds the client and
  file identities and requires a changed generation after save. The client
  is responsible for the meaning of the product's save and open operations.

On success the output contains only `completion.json`, `project.json` and
`delivery.json`. The last file binds `local_project_reopened` to the proof
hash and `local-project://in-place`. Once the complete run passes, use
`devcoordinator2 local-project deliver --params-file REQUEST` (or `-` for
standard input) with the normal delivery fields, target `book`, kind
`local-project`, the release ID in the profile and those exact completion
and verification filenames. The request's `path` is the registered checkout.
The CLI answers a fresh challenge over the local Unix socket by rechecking
the saved project without opening the product again. A plain API call,
browser, copied proof or stale generation cannot supply this observation.
Keep the qualified receipt and all four limitations with the outcome.

## Prepare

### Clock lifecycle and explicit reuse

`review.policy.status` reports the current review window, its source, clock
state, start (`clock_start_ms`), due (`clock_due_at_ms`) and escalation
hard-stop (`clock_hard_stop_at_ms`) timestamps, and whether a user choice is
required before an existing scope can be used again. An active, completed,
retired, or legacy-only clock is shown with plain-language dates and available
actions. `review.policy.set` accepts
`clock_action` values `follow_existing`, `reset_existing`, `start_new`, and
`retire_existing`. Setting a policy for an existing scope without an explicit
choice returns `clock_choice_required`; it never silently carries an old
window or hard-stop into new work. Historical clock actions are retained in
Coordinator history. Legacy runtime state marked `schedulingActive:false` is
migration evidence only and cannot block Coordinator implementation.

On creation, a matching local work context with a valid native alarm can
register the initial recipient. Subsequent requests may extend that same
thread's lease in the same scope and namespace. Reading a policy, following
its clock or waiting for expiry cannot reassign it. After expiry the existing
reminder remains available through `agent.message.poll`. An attributed call
receives inline reminders only for its workstream and recipient, or for its
unassigned workstream. A live native lease suppresses duplicate fallback
delivery, including claims and acknowledgements.

To register an existing scope or deliberately transfer it, submit
`review.delivery.register` with the exact repository and workstream,
`owner_thread_id`, `mode` of `codex_alarm`, `alarm_namespace`,
`capability_revision` of 1 and a future `lease_expires_at` in UTC milliseconds
within 48 hours. Verify the resulting owner, route and expiry and reconcile
pending alarms with `review.delivery.pending`. The current dates and completed
receipt stay in place.

`review.prepare` accepts:

```json
{"repository_id":"project-alpha","workstream_id":"spec","window_start_ms":1000000,"window_end_ms":605800000,"offset":0,"limit":10,"before_decision_seq":null}
```

CLI: `devcoordinator2 call review.prepare --params-file /absolute/prepare.json`,
using the complete object above. Optional fields are `workstream_id`, `offset`,
`limit`, `before_decision_seq`, `outcome_cursor` and `outcome_limit`.
Each evidence and decision page accepts a `limit` of 1 through 10, defaulting
to 10. The evidence `offset` starts at 0 and cannot exceed 100000 or the
available evidence count. Use the returned `next_offset` to continue.
The same numeric bounds apply to `review.show` and `release.evidence_show`.
`performance.reviews` uses that limit with a `before` cursor.

Outcome rows have a separate page size of 1 through 50, defaulting to 8.
Pass `usage.outcomes.nextCursor` as `outcome_cursor` with the original scope
and timestamps to continue until null, even on a page with no outcome rows.
When `usage.activity_page` is present, append `usage.activities` at its
`offset` and check against `total_rows`. Otherwise the complete table repeats.
Count shared totals once. Transport pagination preserves all categories.
The activity rows retain operations, measured active and elapsed time, waits,
retries, rework, token components, prices and their coverage when supplied.
An activity can have measured work even if it has no token observations.
The same outcome limits apply to detailed
`performance.overview` and `performance.review` responses.
The window is half-open, nonempty, within nonnegative signed-64-bit Unix
milliseconds, and never in the future. There is no calendar-duration cap:
coalesced offline/specification gaps keep the entire original start/end pair.
The [Usage API](codex-usage-consumer.md) supplies the exact window. Its counts, time dimensions,
activity, provenance, source schema/taxonomy coverage and explicit gaps are
returned without copying them into persistent tables. `source_refs` names the
canonical combined repository/window source; contributing account identities,
private collector paths and raw model/tool contents remain undisclosed.

Review preparation and recording allow 500 milliseconds for foreground usage
reads across collectors. A cold read can continue in the background for up to
five minutes. When coverage indicates a refresh in progress, retry the same
scope and timestamps to collect the result. Completed sources remain visible
with partial coverage. Records must acknowledge any remaining gaps.

The review preserves measured wall time, elapsed execution time and cost
availability reasons. Concurrent collectors may cover the same intervals.
Where their combined duration is uncertain, the largest measured interval
union gives a lower bound and the exact value remains unknown. Counts and
costs with no measurement remain unknown.

The bounded evidence page includes existing outcomes and retained run identities
overlapping the window, plus standing decision excerpts and supersession links.
Run entries expose actual `source_sha256` and `config_sha256` when their retained
evidence still exists; missing bindings are null and explicitly listed as gaps.
`next_offset` advances the evidence page; `next_before_decision_seq` independently
advances decisions. Current outcome state is contextual, not reconstructed
historical task state. Follow `task.history` and `decision.tail/search` for full
acceptance/rationale. For run evidence, copy the complete
`{"kind":"run","reference":"WORKTREE_ID/RUN_ID"}` from the row's `source`.
A bare run ID or a build URL cannot identify the retained run.
Use measured attribution and wait intervals only when supplied. Never
allocate repository totals to an individual workstream or task.
Retained history can expire and reads disclose bounded/truncated coverage.
User waits and intentional repeated release validation are not inferred waste.

## One project assessment and durable changes

The responsible agent gathers one repository-wide assessment across task
owners. Check the active schedule and registered owner before collecting it.
A project receipt without a workstream advances all active, fully covered
windows in that repository. It preserves partial windows, other repositories,
and pending changes. The live project registration takes precedence, followed
by the earliest covered registered stream. Use explicit transfer for handoff.
Keep separate evidence and authorizations for other repositories in the project.

Call `review.snapshot` with `repository_id`, `window_start_ms`, `window_end_ms`.
The summary contains the shared totals, gaps and evidence references. Keep the
same three values, add the returned `snapshot_id` and select each `section`
(`activities`, `outcomes`, `evidence`, `decisions`). Start at `offset: 0` and
append `rows` at each `next_offset` through null. Check the four counts. Empty
sections need no read. This bulk path includes all task rows and registered
worktrees. Decisions are excerpts with references to the original history.
Use scoped `review.prepare` to validate any separate stream receipt. Snapshots
expire after 15 minutes or earlier on eviction or restart. Restart on expiry
without mixing results. Recollect pending usage after refresh.

For each new completed review include `record.assessment`. Describe verified
and unfinished `outcomes`, elapsed delays in `criticalPath`, cross-stage agent
choices and cost in `development`, and the effect of prior trials in
`priorEffect`. Supply four distinct explanations of 24–1200 bytes each.
In `findings` cover every `avoidable_work` observation exactly once. Cite
non-total evidence on the observation. Each entry has this shape.

```json
{"observation":0,"cause":"repeat-discovery","action":"trial","response":"Reuse parsed configuration after checking its digest and settings.","previous":null}
```

Use the zero-based observation index and a stable repository-local cause
(3–100 lowercase ASCII letters, digits, dot, dash or underscore). Give the
specific response in 32–800 bytes. Reuse the current workflow reference as
`previous` whenever the cause is already tracked. Choose one `apply` for an
`applied` review. Other causes can start an owned `trial` or `instrument` a
missing measurement even during inconclusive work. Choose `link` to cite a
tracked action, or `reject` with an evidence-based reason of at least 64 bytes
for an uncommitted proposal. Use an empty array when nothing was avoidable.
After two later nonoverlapping project or matching stream intervals, reassess
escalated actions. A third deferral requires progress on the oldest cause.
Use `reassess` for an applied
change and preserve its original method and criteria. Promotion to `apply`
requires a verified baseline. Use a separate record to promote a trial.

Before each task read `review.workflows` with `repository_id`. Pass
`next_after_cause` as `after_cause` until absent. Inspect all streams, even
retired schedules. Match the method and workload against the task and current
authority. `agent.instruction.current` highlights actions and `task.update`
returns `review_workflows` on work and completion when available. Record a
specific execution decision for the actual change and task, including the
cause and task ID as separate whitespace-delimited words. During work use
`review.use` with `repository_id`, `reference`, `cause`, `outcome_id`,
`decision_id` and a 32–500 byte `note`. For a repeated step supply
`step: {before_ms, after_ms, evidence}`. If a matching opportunity was missed,
give a 32–500 byte `skipped_reason` instead of step times. This appends task
history once for each skip or use. The same evidence can be retried. A later
use can follow a skip. A skip never counts as proof of use. Record actual use
between task start and verification. The workflow shows `baseline` and
`verified_outcome` together for comparison, even if a later task has started.
Step measurements alone cannot establish
an end-to-end gain. A retained or reverted revision needs use on its exact
result task. Keep the original assessment unchanged on measurement. An older
applied record without one keeps that absence. Existing open changes and
retained methods use their record ID as the initial cause.

## Record and revisions

`review.record` accepts
`{record_id?: string, expected_revision: integer, record: ReviewRecord}`.
CLI: `devcoordinator2 call review.record --params-file /absolute/record-request.json`.
Use `expected_revision:0` for creation, or `record_id` and the current
`expected_revision` to append revision N+1. All writes
retain prior revisions. A stale revision fails atomically. Repository,
workstream and window identity cannot change across revisions.

New `ReviewRecord` writes use camelCase and `version: 2`. Version 1 receipts
remain readable with their original completion rules. Supply `repositoryId`,
`projectId` (same Coordinator repository), optional `workstreamId`,
`windowStartMs`, `windowEndMs`, `outcomeId` (required when applying or measuring
a change), `efficiency` and `experiment` (`OptimizationExperiment`). The experiment
contains `hypothesis`, `evidenceRefs`, `alternatives` (2–5 distinct choices),
`chosenAction`, `baseline`, `successCriteria`, `rollbackCondition`, `disposition`,
`resultEvidenceRefs`, `scopeRepoId`, `preservesQuality`, `reason`, `observations`,
and optional `comparison: {narrative, inputChangeReason?}`.

The subject is the agent's workflow. Choose the most consequential observed
activity, compare alternative ways to do that work and identify who will
measure the next comparable task. Here is an applied review's `efficiency`
object with illustrative task and run references.

```json
{
  "activity": "coding",
  "workflowChange": "Reuse the previously verified configuration during discovery.",
  "comparableWork": "A configuration update passing the same acceptance checks.",
  "owner": "implementation agent",
  "nextMeasurement": "At the next verified configuration update compare task wall time, then API cost.",
  "baseline": {
    "outcomeId": "task-a",
    "startedAtMs": 1100000,
    "verifiedAtMs": 1700000,
    "quality": {"kind":"run", "reference":"WORKTREE_ID/RUN_ID"}
  }
}
```

Use the first recorded entry into `in_progress`, falling back to task creation
when no such event exists. Include elapsed waits, concurrent work once, retries
and required checks through actual verification. The reporting window can
start later than the baseline task. The verification must fall inside the
window. Use the actual passing task-bound run finish, a qualified delivery
linked to the task, or a completed task with verification and its recorded
`done` timestamp. Cite the same quality reference in the corresponding
evidence list. A research or specification outcome needs no deployment.

`baseline` contains `evidenceRefs`, `interpretation` and `missingMeasurements`.
It references canonical measurements instead of persisting their numeric totals.
Every current prepare gap must be acknowledged. An evidence reference is
`{kind, reference}` with kind `usage | outcome | decision | run | release`.
Outcome/decision/run/release references must resolve in this repository. Baseline
usage references must exactly match the reviewed repository and window. Result
usage references are `canonical-usage:REPOSITORY_ID:START_MS:END_MS`, with
`START_MS >= windowEndMs`, `END_MS > START_MS` and `END_MS <= recorded_at_ms`.
They are read from canonical indexed sources, not accepted as supplied numbers.
Baseline and all distinct result windows share the same 500-millisecond query budget.
General observations may cite either the baseline or declared result usage refs.
Decision
references accept either permanent decision IDs or their stable refs.

For `retained` or `reverted`, append to the exact `pending_follow_up` returned
by `review.prepare` for that repository and workstream. Copy its `record_id`
and `revision` to `record_id` and `expected_revision` and its `reference` to
`efficiency.followUpOf`. Keep the original window, action, baseline task and
references, acceptance and rollback criteria, owner, workflow and measurement
plan. Supply `efficiency.result` in the same shape as `efficiency.baseline`,
using the comparable task's own identity and events. It must start after or
at application. Supply exactly one canonical result usage window covering
that task through verification and a substantive `comparison.narrative`.
Both usage sources must have contributed measurements. The Coordinator
checks the timed quality pair, even when other evidence references exist.
Result coverage gaps use `result_usage_partial_or_unavailable`,
`result_total_tokens_unavailable`, `result_usage_query_budget_exhausted` and
`result_active_time_partial` where applicable; acknowledge them in
`baseline.missingMeasurements`.

Use matching tests, delivery targets or verified task kinds. Explain changed
source or configuration with `comparison.inputChangeReason`. The narrative
must establish comparable workload and preserved quality. Evidence validation
alone cannot prove causality. Repeating required verification on a frozen
candidate remains valid.

Design time is wall time from task start to verification. Retaining a change
requires shorter design time, or equal design time and a lower complete
official API-equivalent cost for the two tasks. Unknown pricing leaves the
cost comparison unavailable. Raw tokens, summed agent time, execution time
and product latency cannot justify retention. A measured regression can be
recorded as `reverted`. The `performance.review` comparison's `efficiency`
contains `design_time_ms`, `api_cost_usd_micros`, `before_cost` and
`after_cost`. Its component fields keep pricing coverage visible.

Each observation is `{kind, interpretation, evidenceRefs}`. Kinds are
`user_wait | intentional_validation | avoidable_work | other`. A completed
review needs substantive interpretation of non-total outcome/run/release
evidence and a standing decision, not just token totals. Missing measurements
may support an explicitly inconclusive or unchanged review, never invented
measurements. Applied/retained actions need evidence of avoidable work, not
only user waiting or intentional validation. `scopeRepoId` must equal the
reviewed repository and `preservesQuality` must be true. This is a validated
review contract, not an execution engine or proof that arbitrary proposed code
preserves quality; actual result verification remains necessary.

Dispositions: `proposed | applied | retained | reverted | inconclusive | unchanged`.
`proposed` is a draft. Other validated dispositions complete the daily review.
`applied` also opens a measurement obligation, one per repository/workstream.
While it is pending, a later window can acknowledge the exact
`efficiency.followUpOf` on a separate `inconclusive` or `unchanged` record
explaining the deferral. Keep the original `owner` and `nextMeasurement`.
It cannot replace or retire the applied action.
Measuring the original action leaves the later review clock intact. Unchanged
requires a specific reason and observations. Review completion never marks an outcome or
release delivered. Field and protocol limits apply to the decision. Activity
breakdowns are served independently with no report size target. `review.show` takes
`{repository_id, record_id?, offset:0, limit:10}`; CLI
`call review.show --params-file FILE`. Pages are at most ten
revisions, ordered append-first, with `next_offset`. The usual 24 KiB page
budget expands to fit one larger decision.

## Delivery evidence

The `release.deliver` deployment request records release metadata.
Qualified delivery uses `release.deliver_evidence` through MCP `call_operation`
or CLI `call release.deliver_evidence --params-file FILE` with:

```json
{"release_id":"RELEASE_ID","path":"/absolute/registered/worktree","run_id":"RUN_ID","check":"build","artifact":"package","manifest_sha256":"64-hex-digest","source_sha256":"64-hex-digest","target":"linux-cli","kind":"local-executable","verification_file":"delivery.json","completion_file":"completion.json"}
```

Kinds include `artifact`, `registry-package`, `local-executable`, `web-deployment`,
`native-console` and [`local-project`](#private-projects-opened-in-place).
The last kind requires the owner's local CLI exchange described above.
A retained artifact tree is selected through the existing hash-bound artifact service. Repository,
manifest, source digest, finished passing run, tree and file hashes must match.
Focused development validation is sufficient for a preliminary delivery; this
does not promote it to complete release/readiness proof.

Without `verification_file`, the receipt remains pending and the release's
status/timestamps are untouched. Qualification requires a verification JSON
file retained by that passing check, not a report supplied inline by a client.
The report is capped at 8 KiB, denies unknown fields, and contains:

```json
{"version":1,"kind":"local-executable","target":"linux-cli","source_sha256":"64-hex-digest","file":"cli","observed_sha256":"SHA256_OF_CLI","checked_at_ms":692199900,"access":"artifact://WORKTREE_ID/RUN_ID/build/package/cli","observation":"executable_smoke_passed"}
```

`file` names another hash-verified file in the selected retained tree.
`observed_sha256` must match that file. `checked_at_ms` must fall inside the
retained run's actual start/finish interval. Kind, target and source must match
the request. A local executable must name the exact retained file in its
`artifact://` access reference; use the existing artifact catalogue/file or
materialization CLI to retrieve it, then restore executable permission before
launching the verified bytes. Artifact and registry-package observations are
respectively `download_matched` and `registry_download_matched` and require a
credential-free HTTPS access URL without query or fragment.

For a verified website, select `kind: "web-deployment"` in the same delivery
request and retain a report like this with the observed response body:

```json
{"version":1,"kind":"web-deployment","target":"web-preview","source_sha256":"SOURCE_DIGEST_FROM_RUN","file":"response.html","observed_sha256":"SHA256_OF_RESPONSE_HTML","checked_at_ms":1789185600123,"access":"https://preview.example.test/journey","observation":"web_route_passed","deployment":{"deployment_id":"DEPLOYMENT_ID","generation_number":3,"http_status":200,"content_type":"text/html; charset=utf-8"}}
```

The identifiers, digests, generation and timestamp above are illustrative;
the passing check must record the real values. The response body and report
belong to the same retained tree. See [Web deployment observations](#web-deployment-observations)
for the source, owned-route and observation requirements. Retaining website
evidence does not turn the website into a downloadable package.

The governed check owns the actual web-route, download or executable smoke
validation and must report its real observation. Coordinator verifies provenance, bindings and
integrity; it does not independently claim to have probed an external registry
or execute repository binaries as root. No inline `verified`/`qualified` flag is
accepted. Without that retained observation, external evidence stays pending.
Qualified receipts retain exact source, target, run, tree, manifest, metadata,
verification-file hashes and access. Re-submitting identical evidence returns
the same receipt and original timestamps; new evidence cannot redeliver an
already delivered release. Receipts survive retained-tree expiry as compact
historical evidence, not a new usage/artifact mirror.

`release.evidence_show` takes
`{release_id, offset:0, limit:10}`; CLI `call release.evidence_show --params-file FILE`.
Use its returned receipt ID with the exact cheap lookup described first.

All new operations retain trusted-local/administrator authorization, governed
artifact no-follow/integrity controls and read-only canonical usage access.
Applicable confirmed assumptions: `DC2-2026-08-29-CODEX-USAGE-SOURCE`,
`DC2-2026-09-04-DAEMON-USAGE-SNAPSHOT-CACHE`,
`DC2-2026-09-03-RETAINED-EVIDENCE-TREES` and
`DC2-2026-09-05-FAILED-CHECK-EVIDENCE`. No new listener, writer, scheduler,
cross-account identity disclosure or external verification authority is added.

## Performance Console projections

Usage responses expose `cost` on repository totals, activities and outcome
rows. `cost.basis` is `api_equivalent`: a deterministic estimate from
provider-reported token observations and the producer's versioned official
API rates for the actual model, tier and date. It estimates the equivalent
API price independently of credits, subscription or invoice spend. Keep
gross input and provider total separately. For valuation use uncached input,
cached input, cache writes and output at their own rates per million tokens.
Reasoning remains an output subset. Missing model,
token component or rate-card coverage yields `partial` or `unavailable` and
never a synthetic zero. Unknown request and token counts remain explicit. The
source collector remains read-only and its provider `total_tokens` value
remains the canonical usage metric. The consumer never substitutes its own
rates for missing producer prices. Administrators can inspect and append
immutable revisions through `usage.rate_card.list` and `usage.rate_card.set`;
each card records model pattern, processing/context tiers, effective dates and
the published source reference.

Three read-only repository-administrator operations expose the existing review/accounting data. Protocol v3 and MCP `call_operation` use `performance.overview`, `performance.reviews`, and `performance.review`.

- `performance.overview`: `{repository_id, window_start_ms, window_end_ms, outcome_cursor?, outcome_limit?, totals_only?}`. Windows are half-open UTC milliseconds. Normal results contain full-scope totals and paginated outcomes; `totals_only:true` uses the narrow provider-total reader (including an all-recorded window starting at zero), without loading outcome details.
- `performance.reviews`: `{repository_id, before?, limit?, record_id?}`. Lists newest logical reviews, one latest revision each, or immutable revisions of one `record_id`. `total_reviews` counts logical records, not revisions. Pages have at most ten records and 24 KiB of record bodies; `next_before` continues the bounded read.
- `performance.review`: `{repository_id, reference, outcome_cursor?, outcome_limit?}`. `reference` is an exact `review-id@revision`, validated against the repository. Returns the record, its canonical window/workstream measurements, resolved evidence and before/after comparisons. Outcome continuation reuses the existing five-minute frozen snapshot.

Outcome effort projections add activity token measurements; rows add the current Plan kind; outcome reports add kind totals before pagination. The existing unmodified v1 numerical accounting semantics remain authoritative. Kinds use direct outcome bindings only; unknown/deleted metadata and unattributed work remain explicit. Time unions are never obtained by adding outcome rows. Display caches are memory-only, and source schemas/privacy controls remain unchanged. A receipt is not proof of causality; comparisons preserve the existing validated narrative, input identity, quality and missing-measurement rules.

Performance chart reads use the existing repository/observation-time token index.
They project provider total observations and their declared activity/outcome, including
covered-observation deduplication and explicit unknown/multi-repository attribution.
They do not scan unrelated repositories' execution histories. The chart usage packet
labels its token-owning-operation basis; complete timing is unprojected rather than
reported as zero. Before/after comparisons still read the complete canonical review
measurements and validate quality evidence. Missing indexed capability falls back to
the reviewed compatible reader. Query failure never becomes a successful empty period.

CLI `--format json` emits compact JSON followed by one newline. The envelope and
all values are unchanged; `--format human` remains the human-readable presentation.
