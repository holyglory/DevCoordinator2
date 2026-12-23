# Command Contract

Envelope and error model: `protocol.md`. Full schemas below exist for the
operations in the exhaustive Rust registry. Every listed operation has a
typed implementation; the generated contract bundle is authoritative for
input/output schemas, policies, CLI routes, and MCP exposure.

The CLI accepts `devcoordinator2 call <operation> --params JSON` or a bounded
`--params-file FILE` (use `-` for stdin). `operations --prefix PREFIX` discovers
names; `schema <operation>` gives its typed parameters and result. MCP exposes
`operations`, `operation_schema`, and `call_operation`. Both use the exact
operation name and typed JSON. There is no v2 command-tree compatibility.
`event.wait` is the blocking multi-filter event/heartbeat operation below.

## ping

Args: none.
Result: `{"daemon_version": "<semver>", "schema_version": 35, "socket": "<path>"}`

## event.wait

CLI: `call event.wait`; MCP: `call_operation` with operation `event.wait`.
The operation blocks until at least one
authorized retained/new event matches, or one or more filter deadlines become
due. One request accepts 1..32 filters and returns at most 100 events.

Each filter has a unique `filter_id`, optional category list
(`test|deployment|planning|health|feedback|other`), optional exact event kinds,
optional repository/deployment allowlists, and optional RFC 3339
`deadline_at`. The request carries one optional monotonic `cursor` and a
`limit`. Omitting the cursor captures the journal head immediately before
registration, so publication cannot fall into a check/subscribe gap. Passing a
cursor replays retained events after it, including an event that arrived before
the wait request. A cursor outside retained history returns `cursor_stale`;
only trusted local or administrator callers receive bounded floor/head
diagnostics.

The result is `{cursor,events,heartbeat_due}`. Each event appears
once with every matching `filter_id`; a filter satisfied by an event does not
also receive a heartbeat. When the shared scheduler wakes, every due unsatisfied
filter for that client is returned together. Events have category-specific,
redacted payloads and global increasing cursors; the journal retains the newest
1,024 entries; public callers receive no global activity counts.
Disconnect and MCP cancellation remove the wait. The daemon has
one scheduler for all waits, not a timer or polling loop per subscription.

Native test, deployment, planning, feedback, repository, access, bug, and
startup changes publish directly. Health changes come from the existing single
host sampler/alert observer, which is the centralized polling boundary for
owned sources without a native event mechanism. No agent, conversation, turn,
task-execution, or wake-up semantics are introduced; clients decide what an
event or elapsed heartbeat means.

## test.list

List visible test summaries with an optional `repository_id`, a page
`limit` from 1 to 50 and the prior page's `next_worktree_id` as
`after_worktree_id`. To inspect one checkout, supply both its physical
`repository_id` and `worktree_id` and omit the cursor. Find the pair with
[`project.context`](project-explorer.md). An exact lookup never substitutes
another checkout. The result can be empty, for example when there is no
visible run for that checkout.

If screenshot storage is slow, the list still returns run results.
`visual_evidence.error_code` and `earlier_visual_evidence_error_code` can
independently report `busy`. Retry for the deferred counts or use
`test.evidence.get` for a known run. See the [list response contract](protocol.md)
for missing, invalid and unavailable evidence.

## test.start

Args:
- `path` (string, required) — any path inside the target worktree.
- `test` (string, optional) — named test from `.devcoordinator.toml`;
  defaults to the file's declared default.
- `checks` (array of unique check names, optional) — diagnostic selection plus
  its transitive prerequisites. Omit for the complete graph.
- `cases` maps checks to selected cases. `targets` identifies the requested
  execution targets. Both participate in matching active work.
- `tier` (`development|pre-merge|release`, optional; default `release`) — the
  cumulative validation tier to run.
- `mode` defaults to `attach`. Intentional replacement requires both
  `mode: "replace"` and the current owner's exact `replace_run_id`.
- `expected_worktree_id` pins the worktree across a wait. If the path now
  identifies a different checkout, the request stops before launch.
- `wait_for_slot` defaults to true in CLI and MCP clients. Set it to false
  for one immediate attempt. `deadline_at` is an absolute RFC 3339 deadline
  across all waits for the original request. If omitted, these clients
  allow one hour from the first request. The server still makes one
  admission attempt per call.

An unselected graph has `complete` proof. Selecting checks or cases produces
`selected` proof and sets `readiness_eligible` false. Focused requests validate
the whole document's syntax, shared settings, selected definitions and all
effective dependencies. `config_diagnostics` reports unrelated draft errors by
field and message when present. At most 16 diagnostics are returned, including
an omission notice if necessary. Errors that affect execution stop the request.
Full configuration validation still checks all definitions.

Console requests address an exact registered worktree. After the usual caller
authorization, repository code runs as its registered non-root account, so the
edge needs no Git or source-write access. Status retains the original `caller_uid`
and includes `execution_uid` only when the execution account differs. A client
cannot choose that account through request parameters. CLI/local-agent requests
retain their existing execution identity.

The daemon confirms a running process under the expected execution account
or a completed launch before returning the start result. Transient commands
use `Type=exec` so the manager finishes setting the account and invokes the
command before the daemon checks the active process. A manager read that
outlasts the ten-second observation window can leave the result uncertain.
The daemon checks the same launcher and unit once more, with a one-second
limit on that final manager call. It never submits another launch. A short
run may already have finished by the time the client reads `test.status`.

Example start result

```json
{
  "run_id": "t20260822T120000Z-1a2b3c",
  "repository_id": "r…", "worktree_id": "w…",
  "test": "unit",
  "requested_tier": "release",
  "readiness_eligible": true,
  "attached": false,
  "source_digest": "<launch source digest>",
  "config_digest": "<launch configuration digest>",
  "status": "running",
  "proof": "complete",
  "selection": [],
  "origin_run_id": null,
  "unit": "devcoordinator2-test-<worktree_id>-<suffix>.service",
  "summary_ref": "summary.json"
}
```

Errors: `repository_not_found`, `repository_config_invalid`,
`worktree_busy`, `tests_draining`, `unit_stop_failed`, `test_start_failed`.
Never `queued`.
The same rules apply to `test.start` and `test.retry`. A reply with
`attached: true` refers to an equivalent active run. The daemon checks the
actual worktree, source and configuration digests, test, targets, checks,
case selection, tier, proof and applicable origin under admission. Earlier
eligibility covers only the original source. A different request stays
separate. Compose independent checks inside one schema-2 graph where possible.

Source identity includes the Git index, actual working bytes, symbolic link
targets and untracked inputs outside the ignored and runtime paths. Local Git
settings that hide edits or normalize line endings cannot make stale results
eligible for reuse. A change to a tracked file's owner execute bit requires
a fresh run. Refreshing the Git index metadata alone does not.

The daemon makes one attempt. On supported contention, connected CLI and MCP
clients preserve the request, resolved test and known worktree identity, wait
for the identified run or admission and try to launch again within the same
deadline. The wait holds no worktree slot.
Before the daemon resolves the checkout, a local client can also hold the
requested directory open for identity comparison. If the path changes
while waiting, verify the intended checkout before submitting a new request.
If the connection drops before dispatch, `test_start_not_connected` allows
resubmission. If dispatch might have succeeded, `test_start_outcome_unknown`
requires inspection of `test.status` and the run's selection first.
If the launcher started but verification failed, `test_start_failed` includes
the run ID in its recovery guidance. Inspect that run with `test.status`
before deciding whether to submit another request. A rejected launch
preserves the observed exit code and cannot produce passing evidence, even
if the launcher later reports success.

An immediate caller handles `worktree_busy` with `test.wait` on the reported
run. For a deliberate replacement, first inspect the run. A changed owner
invalidates the decision. Only a successful replacement returns the actual
`superseded_run_id`.

`test.admission.status` reports whether admission is `open` or `draining`,
the bounded drain or startup recovery reason, lease state and active run IDs.
`start_request_slots_available` shows how many start requests the daemon can
accept immediately. When this is zero, a new start or retry can return `busy`
even while admission is open. `test.admission.wait` waits for open admission
and an available request slot until its RFC 3339 `deadline_at`. It never submits
work or reserves a slot. `test.wait`
waits for one run to finish and returns `wait_deadline_reached` when it does
not finish in time.

## test.container.create | start | inspect | remove | retry

These operations are the supported Docker boundary for temporary test
containers, including solver containers and Coordinator-owned PostgreSQL
fixtures. Requests carry the registered worktree `path`, accepted `run_id`,
`check`, and (for create) an image plus argv; they do not accept a Docker
socket, host path, privilege flag, or raw Docker option. The daemon adds exact
run, check, repository, worktree, purpose, and opaque owner labels, persists
the container identity, and verifies both the full ID and exact name are absent
after forced removal. `inspect` returns the bounded state, exit code/signal,
labels, native-start flag, cleanup attempts, retryability, and next action.

Cleanup results use `cleanup_pending`, `cleanup_complete`, or
`cleanup_failed`. Current-run reconciliation, startup recovery, and `retry`
reconcile retained ownership; failed or pending run cleanup prevents a passed
result. A removal timeout still produces `cleanup_complete` when independent
checks prove both exact ID and name absent, with the command failure retained
in the attempt. Repeating completed cleanup returns its existing receipt.
Unrelated containers are never selected by name or prefix alone.

Fixture handles hold active leases. Removal and retry refuse an active
fixture or cached template; retiring the handle releases its lease. A cached
template can outlive the run that created it, so that run does not owe template
removal while the pool still owns it. Process death releases the lease and
startup recovery reconciles its persisted exact identity.

Active fixture use and an operation already in progress have separate leases.
Cleanup or start contention reports typed transient
`container_operation_in_progress` with `retryable: true`; it does not claim
that a fixture is still active. Completed receipts are reusable without
waiting for another mutation lease. Retention preserves ownership while
either lease is held.

Owned fixture cleanup observes an already-admitted operation within its
existing phase budget. A short metadata-only conflict can wait before the
original cleanup starts; after Docker returns, only receipt persistence is
retried. A settled removal or ownership failure is not retried by this wait.
The same absolute budget caps owned-cleanup Docker commands, and expiry keeps
the cleanup obligation pending instead of claiming success.

Finalization seals new container creation before taking its cleanup snapshot.
Already admitted creation remains visible through its persisted intent and
active-use lease; if it is still active, the run retains a pending cleanup
obligation and cannot pass. Ordinary mid-run cleanup leaves creation open.
A refused start of a removed container preserves its completed receipt, and
any unresolved matching-label candidate keeps crash recovery incomplete even
when its original name is absent.

Ownership survives replacement of `current/` in one per-run record under
`.devcoordinator/test/containers/pending/<run-id>/`. After every container is
proven absent and all leases are released, that directory moves atomically to
`containers/receipts/<run-id>/`. Requests resolve the exact run; startup scans
pending ownership. Completed receipts expire through the existing run-log
retention path. Pending or failed ownership survives expired logs.

Older shared fixtures can acquire a typed receipt only when the current run's
retained `containers.json` contains that exact ID and Docker inspection proves
the expected fixture name and all ownership labels. Labels alone, an unrelated
name, or a missing historical receipt cannot authorize adoption. Inspection
and retry refuse those cases instead of reconstructing ownership from guesses.

Additive `targets: ["api","ui"]` selects multiple declarations for one invocation,
instead of `test`. `checks` accepts qualified `target/check` names, and
`cases: {"target/check":["case-id"]}` selects exact cases. Responses retain
`targets` and `case_selection` through completion and retry; namespaced check
identities have a readable `display_name`. Run history preserves target names.

Every dependency-ready leaf enters host-wide adaptive admission immediately.
`after` requires terminal completion; `requires` requires success. Failed
preflights mark their declared targets `invalidated`; unrelated branches
continue. Process exit or an inherited exact completion event advances the
graph. A leaf `timeout_seconds` is a failure ceiling and produces `timed_out`;
the test-level value is the outer watchdog. Neither can produce success.

## test.retry

Pass `path`, optional `test`, the `run_id` of an original completed full run
and one failed `check`. The start controls for waiting and intentional
replacement also apply. A retry alone cannot replace active work.

| Result | Meaning |
| --- | --- |
| `proof: "retry"` and `origin_run_id` | Matching evidence permits reuse of completed prerequisites with verified artifact receipts. Other prerequisites run again. |
| `proof: "selected"` and `fresh_from_run_id` | The old evidence went stale. The same valid selection runs afresh with current prerequisites. No prior result is reused. |
| Invalid origin or selection | The previous result remains available for diagnosis. Inspect the origin and current definitions before choosing a different selection. |

Both successful paths keep the old evidence and return diagnostic results.
Release readiness requires a fresh complete passing release graph.
A duplicate record for the requested run makes its origin ambiguous. The
service refuses the retry before replacing an active run. An unrelated old
receipt cannot supply the origin or hide the selected record.
Missing or corrupt evidence cannot establish a valid selection. Inspect
`test.history` for `retry_origin_invalid` or `retry_selection_invalid` and
compare the original request with the current configuration. A failed
fingerprint comparison on well-formed evidence can trigger a fresh diagnostic.

Registration, start and retry can return `busy` with
`recovery.state=repository_registration_busy` when the database cannot
complete the registration or relocation check. No new run has started.
The connected CLI and MCP clients resume a refused start or retry within
the original deadline. Other callers can resubmit the same selection when
the transaction finishes. Leave the original check and run identity intact.

## test.status

Args: `path` (required).
Result: the current `summary.json` fields (see below) plus `summary_path`.
Successful runs carry **no log text**. Error: `test_not_found`.

If the executor exhausts writable space or its quota while publishing the
report, the failed run carries `termination_reason=storage_exhausted`. The
last published report can also be `incomplete`. Preserve the run and its
evidence. Inspect `storage.capacity`, restore writable space through the
supported storage controls and verify the affected filesystem before retrying.
Admission refuses a replacement with `storage_unavailable` when the test
directory has no available blocks or inodes.

Graph status additionally carries `requested_tier`, `readiness_eligible`, `proof`
(`complete|selected|retry`), `selection`,
`origin_run_id`, `check_summary`, ordered `checks` (state, monotonic duration,
exit status, declared artifact receipts, and logical log references), a
bounded structured `failure_index`, and `source_changed`. Each failure entry
contains check/case, exit code or signal, typed termination reason, normalized
source location when supplied, error category, bounded expected/actual values,
duplicate fingerprint/count, origin, and supporting logical log references.
It contains no raw output, stack, absolute path, or arbitrary reason prose. The
referenced Rust check report is schema 2 only; schema
1/Python reports are rejected rather than translated. It includes
`capacity {learned_capacity, effective_capacity, capacity_wait_count}` plus
bounded preflight/check/case counts. States are `pending|running|passed|failed|reused|`
`timed_out|invalidated|not_meaningful|cancelled|unsafe`. Capacity-wait counts,
expanded-case totals, and preflight totals remain bounded summary fields.

Checks may report `resource_waiting`, `phase`, and `phase_durations`.
Each phase reports summed execution `duration_seconds`, separately measured
`elapsed_seconds` (null when unavailable), and its node count. A database case
also includes `phases` for fixture preparation, case execution and cleanup.
Fixture and cleanup log selectors require both check and case identities.
Measurements never control success progression.

While a check waits, `checks[].execution.capacity_wait_ms` includes the
time already spent in the current wait. A queued process has no process
start time. Use the optional `admission` on a check or one of its cases to
see what can proceed. It reports `location` (`local` or `remote`), with a
numeric `host` and `role` (`execute` or `collect`) for approved remote work.
While waiting, `wait_ms` is the age of the oldest live request, measured
on the monotonic clock. `queue_position` starts at one and describes arrival
order within the queue. Fair turns and resource eligibility can change grant
order. A missing observation gives no position or time estimate.

The waiting `reason` can be `local_capacity`, `administrator_cap`,
`remote_host`, `coordination_capacity`, `resource_conflict`, `verifying`,
`memory_emergency`, `sustained_pressure` or `fair_turn`. Keep the admitted
request and its original deadline. Inspect `test.capacity.get` and wait for
the tracked run. No status field authorizes a duplicate start or a cap change.

summary.json fields (result schema 2; schema 1 is not read or translated):
`schema_version`, `run_id`, `test`, `requested_tier`, `readiness_eligible`,
`proof`, `selection`, `origin_run_id`,
`status` (`running|passed|failed|timed-out|cancelled|interrupted|superseded`),
`started_at`, `finished_at` (null while running), `duration_seconds`,
`exit_code` (null unless exited), `stdout_bytes_observed`,
`stderr_bytes_observed`, `caller_uid`, `client`, `check_report_ref`, and
`log_catalog_ref`. Retained-byte and truncation compatibility fields are not
accepted; complete per-leaf metadata lives in the log catalogue.

The summary and its history row record the controller's admission and
finalization times. The executor timestamps in `check-report.json` describe
the work inside that interval. The two starts or finishes can fall in
different seconds. A retained report must agree with the plan and the
controller on the run, test, selection, proof and tier. Keep each original
timestamp when reviewing evidence.
When a check declares `coordinator-json`, the summary also carries
`failed_diagnostics`, native execution state, and cleanup status. A nonzero
diagnostic count is terminal failure even if the reporting command exits zero.

## test.container.diagnostic

Args: the same exact `path`, `run_id`, `check`, and `container_id` as
`test.container.inspect`, plus `byte_offset` (default 0) and `max_bytes`
(default 16384, maximum 49152). The result returns verified diagnostic metadata,
bounded `text`, and a `next_byte_offset` when another page remains. Offsets
must follow UTF-8 character boundaries. Each read verifies the private retained
file against its recorded size and SHA-256 before disclosing content.

Ordinary inspection returns metadata only. Unexpected fixture exits retain up
to 500 log lines and 64 KiB before exact cleanup, with exit/OOM state and an
explicit truncation flag. A failed capture leaves a retryable cleanup obligation
and preserves the container for `test.container.retry`. Normal cleanup creates
no failure log. Diagnostic files expire with their owning run's existing
retention policy; no diagnostic is `log_not_found`, and missing or changed
retained bytes are `test_log_unavailable`.

## test.capacity.preview

Use the registered non-root execution account locally. Supply `path` and the
single `check` to inspect. Supply the same optional `test` or `targets`,
`checks`, `cases` and `tier` as the proposed `test.start`. The singular
`check` identifies a leaf inside that selection. It does not narrow the
selection. Omitting `tier` selects release as on start.

The operation validates the inputs and returns `uid`, `gid`, `repository_id`,
`worktree_id`, `test`, `check`, `requested_tier`, `source_digest`,
`config_digest` and `binding_digest`. It never launches the test, acquires a
slot, edits a policy or reserves the result. Do not send an identity, host,
role or digest as a request field. A remote Console identity cannot perform
a local preview. Correct an invalid or ineligible selection before previewing
again. Use an ordinary managed start for local work.

An input in `consumes` rules out legacy wrapper admission. Keep the dependency
declared, even when only hashing or transmitting a sealed packet. A dedicated
[pinned transport](instance-configuration.md#pinned-transports) may consume
declared inputs. Its preview also returns `transport` with the role, local
estimates, input and dependency counts, quiet flag and count of exclusive
resources. Its source and configuration digests cover the program,
dependencies and transport permissions. Unrelated source edits do not
invalidate this approval. A server in `execution.list` supplies neither an
approval nor a numeric wrapper host.

Only the separate [instance policy](instance-configuration.md#remote-test-coordination)
can authorize that exact binding. For legacy wrappers a different source,
checkout, command, selection or effective configuration needs a fresh review. Treat the response
as private administrative data. Keep it out of repository files and logs.

## test.capacity.get | test.capacity.set

- `test.capacity.get` takes no arguments.
- `test.capacity.set` takes `{cap: integer|null}`. An integer sets the
  administrator maximum; `null` restores uncapped Auto admission. Lowering a
  cap never kills active work.

Both return `{learned_capacity, effective_capacity, cap, active, waiting,
paused, last_adjustment}`. `last_adjustment` is null or `{event_id, at, actor,
reason, previous_capacity, new_capacity, cap, p95_cpu_percent,
p95_memory_percent, saturation_fraction, epoch_seconds}`. Evidence values may
be null when unavailable. Use `call test.capacity.get` to read and
`call test.capacity.set --params '{"cap":null}'` to restore Auto admission.

Auto remembers its learned limit across restarts. When local checks are
waiting at that limit, two consecutive samples about 15 seconds apart with
CPU below 98% and memory use below 90% can admit more work. The increase
uses the smaller idle core estimate, with at least one extra check and at
most twice the current concurrency. The queue length and any administrator
maximum bound the increase. A new observation period starts after growth.

CPU use at or above 98% must continue for three minutes to pause new grants
or trigger a reduction. Lower or missing readings and missed samples reset
that timer. Short peaks remain visible in the reported CPU percentile but do
not penalize later growth. Memory emergencies still pause grants immediately.
The broker preserves work already running during a CPU pause and resumes
after two readings below 95% for both CPU and memory.

While a run with approved remote work is registered, the optional `remote`
object reports `execution_limit` (2), `collection_limit` (1), `executing`,
`collecting`, `waiting_for_execution` and `waiting_for_collection` for legacy
wrappers. Its optional `transports` field reports `active`, `waiting`,
`local_millicores` and `local_memory_mb` for pinned transports. Overall
`active` and `waiting` include remote work. A full local Auto budget can
coexist with approved remote work. The administrator maximum and pressure
pauses apply across all three kinds of work.

## test.log.catalog

Args: `path` plus optional `run_id` (current by default), `check`,
`phase` (`executor|check|discovery|fixture|case|cleanup`), `case`, `stream`, opaque `cursor`,
and `limit` (1..100). The result is a stable page of content-free entries:
logical `log_ref`, bytes, lines, first/last byte times, complete/truncated
state, SHA-256, age expiry, depth rank/limit, and structured-evidence
availability, plus `next_cursor`. It never returns log text or an absolute
path.

## test.log.tail | search | range | failure_context

All retrieval is bound to one authorized logical reference and one immutable
snapshot, with a complete encoded response below 64 KiB:

- `tail` requires `phase` and `stream`, defaults to 50 lines, and accepts
  `max_bytes` up to 48 KiB.
- `search` additionally requires literal `text`; it accepts bounded match and
  surrounding-line counts. Metacharacters are ordinary bytes, not a regular
  expression.
- `range` accepts exactly one inclusive line interval or zero-based half-open
  byte interval. Binary byte results use base64.
- `failure_context` requires one exact phase/stream selector, ranks recognized
  failure references for that stream deterministically, and returns bounded
  line-addressed excerpts; it never silently chooses another stream or invokes
  a language model.

Every content row carries one-based line numbers and zero-based byte offsets.
`next_cursor` continues without rereading; a changed or expired target returns
`cursor_stale` or `log_expired`. Returned text is explicitly untrusted test
output.

## test.scratch.hold

Pass a registered checkout's absolute `path`, its exact terminal `run_id` and
`until_ms` in Unix milliseconds within the next 24 hours. A failed, timed-out,
cancelled or interrupted current run can be protected while investigating.
New tests in that checkout must wait or use another checkout. The response
reports `held` and the deadline. To release early, send the same path and
run with `until_ms: 0`. Releasing permits normal cleanup and leaves the files
in place. A different run cannot inherit the hold.

## test.scratch.retention.retire_aged

Repository administrators can select up to 128 positively identified old test
output files in one terminal `.devcoordinator/test/current/scratch` directory.
Supply the registered checkout path, the checkout and scratch device/inode pairs,
the exact run ID and current `summary.json` SHA-256, an age cutoff, and each
selected file's relative path, native device/inode, size, modification time and
change time as decimal strings of nanoseconds since the Unix epoch. Both the terminal finish and the
file modification must precede the stricter requested or configured retention
cutoff.

After a committed move of a registered historical directory, use its current
path and the original file identities. The retirement operation checks the
recorded physical directory identity. Historical directories remain unavailable
for test execution.

The operation checks test admission, live use, and retained run protections.
It preserves current metadata, other scratch files, nested source repositories,
links and younger files. Each requested file has a separate result and logical
bytes retired. If a raced replacement cannot be returned to its original name,
the result identifies its private recovery directory beneath `.devcoordinator/test`.

A separately reviewed directory can be selected with `files: []` and
`directory: {"name": "...", "decision_id": "..."}`. The current run must have
one native Python pytest check. Its plan, report, history and producing
fixture must match the independent review. For a check invoking
`.venv/bin/python -m pytest <suite>/<test>` at the checkout root, the first
component of the selected test path identifies the suite. The verifier
inspects the recorded `<suite>/conftest.py` without executing it.
Use one relative path. The only supported arguments after it are `-q`,
`-v`, `-vv`, `-s`, `-x`, `--quiet`, `--verbose`, `--disable-warnings`,
`--tb=short`, `--tb=long` and `--tb=no`. A check that sets `PYTEST_ADDOPTS`,
`PYTEST_PLUGINS`, `PYTHONPATH`, `TMPDIR`, `TEMP` or `TMP` leaves the
selection on hold.

For either kind of directory, the reviewed fixture must have an explicit
`import tempfile` and an unambiguous module-level
assignment such as `work = tempfile.mkdtemp(prefix="sample-")`. Use a literal
prefix of ASCII letters, digits, underscores or hyphens with at least one
letter or digit. Comments, quoted code and computed prefixes supply no proof.

The prefix `pytest-of-` is reserved for pytest. Its user directory must
belong to the running account and match the pytest directory structure.
A fixture-created directory must match the declared prefix followed by
eight lowercase ASCII letters, digits or underscores. Only directories
may appear at the top level of that tree. Hidden and protected paths stay
in place.

Each call stages one complete directory on the same filesystem and rechecks
the producer and full content and link manifest after the rename. Changes,
external links and active or protected runs preserve the data.
An interrupted staging directory is reported again when the same selection
is retried.

The independent data decision title is
`Verify terminal scratch directory <name> for <worktree_id>`. Its technical
note binds `kind: terminal_pytest_scratch_tree_v1`, the worktree and run IDs,
name, original plan root (`origin`), SHA-256 values for the plan, report,
summary, conftest and manifest, `user_consent_source`, device, inode and total
regular-file `logical_bytes`. The manifest hashes a compact UTF-8 JSON pair
of relative path and metadata, followed by LF, for every entry in bytewise
path order. The root path is the empty string. Metadata keys in order are
`dev`, `ino`, `mode`, `uid`, `gid`, `nlink`, `size`, `mtime_ns`, `ctime_ns` and
`content`. Times are signed decimal strings. Root ctime is the empty string
because the staging rename changes it. Content is a lowercase SHA-256 for a
regular file, the stored target for a symlink, and the empty string for a
directory. Regular files and links must predate both the cutoff and the end
of the run's final timestamp second.

## test.log.retention.get | test.log.retention.set

`get` takes no arguments. `set` requires positive `max_age_seconds` and
`case_depth`; defaults are 86,400 seconds and three histories per logical case.
A completed leaf is removed when it exceeds either boundary. Changing the
setting wakes cleanup immediately; active runs are never removed. Both return
the stored settings and last bounded cleanup state. This requested
administrator action is immediate and has no second confirmation dialog.

An unlocked incomplete run left by interruption or supersession is retained as
truthful partial evidence (`complete: false`) and receives its own age/depth
bucket so it cannot evict sealed history. A malformed unrelated run never
denies an exact selected-run query; the selected run itself remains strict.

## test.artifact.catalog | test.artifact.file

`catalog` requires `path`, `run_id`, and `check`. Without `artifact` it returns
the bounded hash-bound tree summaries and run/source/config/proof identity.
With an exact artifact name it verifies that entire retained tree and returns a
stable file page using `offset` and `limit` (1..100); callers may bind later
pages with `manifest_sha256`. Results contain only declared artifact names and
relative file names, sizes, counts, and SHA-256 values—never a private source or
storage path.

Verify `run_complete`, `run_status` and the selected check's verdict. An
ordinary failure can preserve diagnostics. For fresh evidence omit `path`
and write to `DEVCOORDINATOR_OUTPUT_DIR` or to the named directories under
`DEVCOORDINATOR_OUTPUT_ROOT`. Fixed paths exclude unchanged files. Historical
snapshots may still contain older files. Verify the producer's embedded
`DEVCOORDINATOR_RUN_ID` and `DEVCOORDINATOR_CHECK_NAME` plus source, tier and
proof before relying on a receipt.

`file` additionally requires `artifact`, relative `file`, and
`manifest_sha256`; `offset` and `max_bytes` select at most 180 KiB. The daemon
reopens every component without following links, verifies the complete file
against its manifest receipt, and returns
`{sha256,total_bytes,offset,bytes,base64,next_offset}`. Errors distinguish
expired, unknown, and changed evidence. The local CLI `materialize` helper pages
these two read-only operations, writes only a new caller-owned destination, and
revalidates every file and tree digest locally.

Both artifact operations use the 20-second evidence read deadline. A daemon
or sandbox bridge response timeout returns `artifact_response_timeout` in
recovery guidance. Retry the exact read with the same run, check, manifest
and offset. Reading retained evidence never submits another test.

## test.evidence.get | test.evidence.image

`get` requires `path` and `run_id`. It returns one path-free projection of the
retained formal-UI bundles for that worktree/run: repository/worktree/run
identity, bundle check/phase/case and formal-run metadata, ordered cells,
available viewport/full-page screenshot identities, and linked screenshot
feedback. It returns no image bytes, selector, action value, entered value, or
absolute path. A retained run with no valid bundle returns
`status: "unavailable"` plus bounded content-free issue codes.

`image` requires `path`, `run_id`, and an `image_id` returned by `get`; optional
`offset` defaults to zero and `max_bytes` is 1..184320. The result is
`{image_id,mime,sha256,total_bytes,offset,bytes,base64,next_offset}`. Every
request revalidates the exact confined PNG and its complete SHA-256 before
returning one bounded chunk. Errors distinguish `test_evidence_expired`,
`test_evidence_not_found`, and `test_evidence_tampered`.

## test.evidence.feedback.*

All operations require `path` and `run_id` and are administrator-only.

- `create` requires one valid `image_id`, 3..2000 characters of plain `body`,
  and 1..64 normalized marks (`pin|rectangle|arrow|freehand|highlight|text`).
  It atomically creates a Plan `user_feedback` task and returns the thread.
- `reply` requires `feedback_id` and `body`.
- `edit` requires `feedback_id`, `comment_id`, and `body`; only that comment's
  author may edit it. Editing the root comment also updates the Plan task title
  and outcome.
- `state` requires `feedback_id` and `state: open|resolved`; the linked task
  becomes planned or done.
- `delete` requires `feedback_id`; only the annotation author may invoke the
  explicitly labelled destructive action. It drops the linked task but keeps
  permanent task and feedback event history.

## test.stop

Args: `path` (required), optional one-line `reason` (3..256 characters).
Result: `{"run_id", "status": "cancelled"}` after the cgroup is proven
empty, or `{"run_id", "status": "<terminal>", "already_finished": true}`.
Errors: `test_not_found`, `unit_stop_failed`.
The reason is stored as `termination_reason` operational metadata and never
changes cancellation into a test failure.

## project.refresh | project.job.status

Call `project.refresh` with `project_id`, a unique `idempotency_key` and
optional `include_remote` (defaults to true). Set it to false for local Git
and checkout observations. Follow the returned `job_id` and `project_id`
with `project.job.status`. The same key returns the original job for the
same actor and scope. Equivalent queued or running refreshes can share a job
when the authorized physical repositories and remote option match. Retain
that job ID across waits, including during automatic inspection recovery.

Both operations can return `refresh_progress` on a refresh. It may be
absent on older records and does not apply to commit or retirement jobs.

| Field | Meaning |
| --- | --- |
| `phase` | Next stage, one of `inventory`, `checkouts`, `retry`, `github_branches`, `github_pull_requests` or `complete`. Check the job state for success. |
| `repositories_total` | Number of authorized physical repositories in the request. |
| `inventories_processed` | Sources with a completed inventory attempt, including unavailable repositories. Excludes a pending comparison or retry. |
| `local_branch_pages` | Published pages of up to 256 local branches, counted once per successful inventory. |
| `remote_branch_pages` | Accepted GitHub pages, including pages read again for consistency. |
| `failures`, `further_failures` | Up to 32 failures with stage, safe reason and applicable repository, physical clone and worktree IDs, plus the number omitted. |
| `checkouts_processed` | Inspections completed since progress recording began, including held and missing copies. |
| `inspection_retries` | Deferred follow-up checks scheduled on this job. |
| `incomplete` | At least one failure has been confirmed. A false value during execution does not guarantee success. |
| `last_progress_at` | Time of the last saved step, including a GitHub page. Can be null before the first step. Polls do not advance it. |

Local inventory has priority over per-copy inspection. Read the resulting
heads with `project.status` or the scoped branch operations. Independently
check the exact head, cleanliness and remote observation needed for your
operation. An incomplete observation cannot establish cleanup eligibility.

Large local inventories can remain in `inventory` across worker visits and
restarts. Follow `last_progress_at` on the original job. The worker compares
complete reads before advancing `inventories_processed` and retries one change
automatically. Use `project.checkout.get` with the registered worktree ID
after publication. Per clone the Git output limits are 8 MiB of branches and
1 MiB of worktrees, with separate bounds of 4,096 additional historical
copies missing from Git and 4,096 deployment generations. GitHub branch
names and heads have an independent 8 MiB budget per pass. The worker
requests up to 100 names at a time and verifies multi-page inventories
again before publishing. Failed listings cannot establish absence.

Match `inventory_revision` across `project.status`, `project.branch.list`
and `project.checkout.list`. Follow a page's `next_cursor` in the same list
and preserve the filters. On `configuration_conflict` discard collected
pages and restart without a cursor. Edit requests still use `revision`.
Inspect `refresh_progress.failures` before using partial results. A failed
local listing preserves the previous data and holds removal on that clone
until the worker obtains a complete listing.

A local branch or worktree listing timeout defers one check per clone on
the same job. `phase` becomes `retry` and `inspection_retries` increases by
one. The worker verifies source identity again and rereads both lists.
Each command has up to six seconds on this turn, within the existing worker
budget. A saved comparison survives the timeout and a worker restart.
Another timeout on that clone leaves the inventory incomplete. A malformed
listing, a permission failure or an exceeded size limit cannot trigger
this retry.

Each inspection batch yields after at most 16 rows, sooner at the worker
budget or after a row reaches the 500 ms slice. The usual Git status allowance
is three seconds. A timeout can schedule one further attempt of up to six
seconds in a later turn, with fresh identity checks. An interrupted older job
resumes at its saved position. Do not extrapolate a percentage or deadline
from the counters.

While the refresh runs, `error` stays empty. At a terminal `partial`
result, read the first failure and the per-source observations. Successful
sources retain their updates. Only a successful refresh advances the
project's `refreshed_at`. Address the reported cause and use a new key for
a new observation. Reusing the previous key retrieves its retained result.

## repository.register

Args: `path` (required). Registration also happens implicitly on first
`test.start`.
Result: `{"repository_id", "worktree_id", "root_path", "worktree_path",
"display_name", "registered": true|false}` (`false` = already known).

## repository.list

Args: optional `include_archived` (boolean, default false).
Result: `{"repositories": [{"repository_id", "root_path", "display_name",
"registered_at", "last_seen_at", "archived_at", "archive_note",
"merged_into_repository_id", "worktrees": [{"worktree_id",
"worktree_path"}]}]}`. Normal collections exclude archived repositories.

## repository.archive / repository.unarchive

- `repository.archive {repository_id, merged_into_repository_id, note}` retires
  an inactive repository while preserving its permanent task and decision
  history. It refuses open tasks, elaboration requests, open releases, active
  deployments, or an active test.
- `repository.unarchive {repository_id, note}` restores an archived repository
  only while its original checkout exists.

Both transitions append `repository_events`. New mutations against an archived
repository return `repository_archived` and name its replacement; explicit
historical plan, task-history, and decision reads remain available.

## repository.status

Args: `path`.
Result: one repository object as above plus, when present, the current test
summary reference (`summary_path`, `status`).

## repository.retire

Args: `{repository_id, note, idempotency_key}`. A trusted local agent or
administrator may use this destructive operation after all planning, release,
deployment, test, lease, and Git safety blockers are clear. It removes the
exact registered repository checkout, every linked worktree, and their
`.devcoordinator` test logs. It never creates a whole-checkout archive and does
not delete Coordinator-owned planning, decision, review, delivery, or event
history. The result returns a compact receipt ID and removed worktree count;
the immutable receipt remains in the authority database. Dirty work, unique
commits, active use, changed identities, and unknown ownership remain blocked.

## config.*

Existing server administrators and trusted local callers can use:

- `config.get {}` returns the configured
  policy's active/stored revisions, reload state, entry count, supported live
  and restart-required settings, validation state, and bounded value-free history.
- `config.env.set {path?, name?, deployment_id?, file, authorized,
  expected_revision}`
  changes one exact declared repository/file pair and activates it atomically.
  A grant validates the ignored regular non-symlink file; revoke can remove an
  obsolete entry without requiring the file to remain present.
- `config.reload {expected_revision}` validates and activates the already
  configured policy. Errors include `configuration_conflict`,
  `configuration_invalid`, and `configuration_restart_required`.

No operation reads environment values into a result, changes the policy
location, grants broader access, or restarts services.

## deployment.* (Phase 3, implemented)

Reference args on every command except `list`: `path` (required) plus
`name` (`web` or `web@checkout`) or `deployment_id`.

- `deployment.list {path?}` → `{deployments: [...], declared: [...]}` — all
  applied deployments; with `path`, also the declared-but-not-applied
  `name`/`source`/`deployment_id` triples of that repository.
  The `state_basis` field identifies the last `recorded` managed state or the
  most recent `observed` inventory sample. Use `deployment.status` for current
  component health before deciding whether a deployment is still serving.
- `deployment.preflight {candidate?: {path, commit}}` →
  `{repository_id, name, ready, blockers: [{component, code, file, message}]}`.
  Deployment administrators can inspect every declared environment-file and
  Docker host prerequisite without registration, port reservation, or runtime
  changes; a candidate preflight also verifies the candidate repository,
  declared source, cleanliness, and exact commit before apply. A
  `docker_network_unavailable` blocker names the missing bridge/veth condition
  and the authorized host-repair boundary; retry `apply`, `start`, or
  `restart` only after preflight is clear. `authorization_required` names the
  exact missing grant; preflight never supplies it automatically.
- `deployment.apply` → status (below) after: validate all environment-file
  prerequisites, fingerprint (spec + commit + dirty flag + source digest),
  reserve ports/domain transactionally, bind the
  [managed project runtime](project-explorer.md#managed-deployment-storage)
  before creating files, prepare the candidate (clean repository worktree +
  optional build) and start components in
  declared order (blue/green for generation-scoped components, in-place for
  stable data-owning ones), prove health, publish the route atomically,
  retire the previous generation in reverse order. Errors:
  `deployment_apply_failed` (detail = JSON of component states; candidate
  components are stopped and removed; nothing is routed), `busy`,
  `repository_config_invalid`. Ambiguous project storage, a conflicting
  lookup or a changed mount returns `configuration_conflict`.
  An identical running specification returns
  the status with `unchanged: true` when the last update succeeded.
  Following a failed update, starting a healthy older component leaves the
  failed update visible. An explicit apply retries the update.
  Native Compose applies validate every declared service. Finite services are
  recreated for a changed candidate, must exit 0, and produce bounded
  generation receipts; long-running services must be running/healthy. An
  instance-authorized ignored `env_file` is passed by validated path only.
- `deployment.status {runtime_only?: boolean}` → `{deployment_id, name, source, repository_id, state
  (running|stopped|degraded|applying|failed), current_generation,
  previous_generation, domain, route_component, route_port, ttl_expires_at, components:
  [{name, type, state, health, generation, binding{kind, identity}, port,
  lease_id?, restarts, owned, independent_control, last_error, services?: [{name, role
  (`finite|running`), state, desired_state, containers, independent}],
  completed_services?: [{service, generation, container_id, image_id,
  exit_code, started_at, finished_at, recorded_at}]}], log_dir}`.
  Managed status also returns `readiness: {ready, expected_components,
  missing_components, pending_apply, source_state, next_actions, blockers}`.
  `source_state` is `current`, `changed_since_apply`, or `unknown`; `pending_apply`
  remains a compatibility alias. Missing declared components
  make aggregate state `degraded`. Status and apply compare current source
  with the applied generation, including successive dirty edits. A running
  component alone cannot prove that current code or a new migration has run. A null
  `pending_apply` means source freshness was not established (including control
  responses), never a readiness success. Lists report runtime state only;
  use explicit status for source freshness. Observed-only
  deployments have no managed-source readiness claim.
  For startup or rollback, pass `runtime_only: true` and the exact
  `deployment_id` to read the selected generation, component health and route
  without reading the source checkout. A path and name still require resolving
  the checkout and its declaration. Both forms use the saved deployment
  specification for runtime-only observations.
  By default a source check has two seconds. Each deployment can have one
  status or wait comparison in progress. Up to four can run across deployments.
  Readers release their slots when they finish, including after cancellation.
  A later request always makes a fresh comparison. If it exceeds the budget,
  another reader is busy, the deployment changes during the check, or the
  caller requested runtime only, the live runtime response carries
  `readiness.source_check_limit` of `timed_out`, `busy`, `deployment_changed`,
  or `skipped`, respectively. In all four cases `source_state` is `unknown`,
  `pending_apply` is null, and `ready` is false. Use
  `deployment.wait` with `state: "source_checked"` for a full comparison.
  A missing route blocks readiness. A route withdrawal alone does not mean
  the last apply failed. A deployment event and the inactive route's
  readiness can include `route_withdrawal_reason`, the guard that failed at
  the time of withdrawal. Older or unmatched records may omit it. Possible
  reasons are `domain_conflict`, `lease_mismatch`, `generation_mismatch`,
  `component_unhealthy`, `runtime_unverified`, `binding_mismatch`,
  `port_ownership_unverified` and `listener_unreachable`. A later healthy
  observation does not erase the historical event. Automatic process
  recovery rechecks the original port and lease across reconciliation
  passes. Clearing the public route cannot remove a recorded domain,
  generation, binding or lease conflict.
  On restart a saved HTTP site must answer its declared health request.
  A saved PostgreSQL dependency needs two consecutive successful checks
  on the same instance. Recovery retries an unfinished check even when
  the container is running and the web process is still responding.
  See [restart diagnostics](deployment-diagnostics.md#a-saved-site-takes-time-to-respond-after-restart).
  A `route_lease_conflict` with present proof of a healthy, independently
  controllable managed Compose component can offer `restore-compose-route`
  in `readiness.next_actions`. Use the returned `deployment_id` and
  `route_component` as `deployment.start` parameters `deployment_id` and
  `component`. The recommendation depends on the selected source, generation,
  binding, previous lease, port, listener and preflight checks. Status does
  not publish the route. Recheck current status and authorization before
  starting because intervening changes can cause a service to resume.
  Verify readiness, route acknowledgement and the original URL afterward.
- `deployment.wait` waits for `applied`, `ready`, `source_checked`, `source_current`, or
  `route_acknowledged` until a caller-supplied RFC 3339 deadline.
  `applied` and `route_acknowledged` inspect runtime only. The other states
  use the full source comparison. `source_checked` accepts either `current`
  or `changed_since_apply`. `source_current` requires `current`, and `ready`
  also requires the runtime and all prerequisites to pass. A busy source
  reader leaves these waits pending within their original deadline. Closing
  the wait connection cancels the observation, including its initial Git and
  digest checks. The wait subscribes
  before rechecking state and wakes on the target deployment's changes,
  including committed route recovery. The existing event scheduler provides
  bounded one-second rechecks for external source edits and unavailable
  notifications. Admission, state checks and idle observation share the original
  absolute deadline; a heartbeat never extends it. Expiry returns
  `wait_deadline_reached` with recovery choices, without admitting a late status
  check.
- `deployment.start | stop | restart {component?}` → status. Whole
  deployment in declared/reverse order, or one component whose declaration
  permits independent control. A declared independent Compose service is
  addressed as `<component>/<service>`; only exact containers carrying the
  recorded project+service identity are controlled, dependencies and finite
  setup are not started, and unrelated services/routes remain. Stop withdraws
  the route for a whole routed component, never for an unrelated Compose
  worker, and never deletes data.
- `deployment.logs {component, generation?, attempt?, tail_lines<=5000}` → `{component,
  tail, log_path | container_id, process_log?}`. Process logs expose retained
  generation and stable startup-attempt identities; omit
  `generation` for the selected current component or provide a retained
  generation when inspecting a failed candidate. `attempt` requires a
  generation. Metadata reports exact identities, availability and retention;
  selectors never fall back to an unrelated legacy log.
- `deployment.rollback` → status with `rolled_back_from`/`rolled_back_to`;
  an owned retained previous source is required (`rollback_unavailable`
  otherwise), including an explicit frozen worktree candidate.
- `deployment.apply` accepts an optional `candidate: {path, commit}` with an
  existing `deployment_id`. Trusted local callers can promote a clean linked
  worktree at the full expected commit into the same deployment.
  Different repositories and changed/dirty candidates are refused before
  runtime mutation. The detached checkout cannot share process
  `persistent_paths` with the original source. Both `deployment.preflight`
  and direct apply block promotion with `configuration_conflict` if either
  the saved deployment or the candidate declares such paths.
  Successful promotion keeps the deployment identity, domain override,
  managed data ownership and generation history.
  Each new explicit-candidate generation retains its validated source worktree
  identity and path separately from the deployment's declaration. Status and
  waits by deployment ID compare that actual origin with the applied receipt;
  a removed/replaced origin is unverified, never substituted with another
  checkout. Delivery qualification retains the same source, generation and
  route checks and also verifies this origin. Rollback carries the retained
  generation's binding and configuration. Older receipts have no inferred
  origin and keep their existing behavior.
  Omitting `candidate` preserves the existing declared-source behavior.
  A later ordinary apply records no candidate binding and resumes tracking
  the declared checkout, even when its content matches the previous candidate.
- `deployment.remove {delete_data=false}` → `{removed, data_deleted,
  deleted_volumes}`. Stops everything, removes containers/units/generation
  checkouts and records; named volumes and PostgreSQL data survive unless
  `delete_data` is true. Repository `persistent_paths` are never touched.
  For an already stopped private process, an exact local keep-data request may
  supply `retire_superseded` with `expected_generation`,
  `successor_deployment_id` and `successor_generation`. Retirement of a
  detached runtime with a declared private file needs a separate version 3
  operator review. The file stays in its original checkout, protected from
  later cleanup. Keep the review and file metadata out of the API call. See
  [retiring a superseded process](deployment-diagnostics.md#retire-a-superseded-process)
  for required checks and detached mount recovery.
- `deployment.set_domain {deployment_id, domain|null, port?, component?,
  public?}` (administrator) → `{deployment_id, domain, ...}`. Sets, changes,
  or clears the routed domain and republishes the route document. Managed:
  the label persists as an override that wins over the declared domain on
  every apply until cleared (clearing falls back to the declared domain);
  `port`/`component` are rejected. The route target is the declared
  `route = true` component or, implicitly, the single port-leasing
  process/docker component; the change is atomic — a refusal persists
  nothing. Observed: edits the observed route; when
  none exists yet, `port` is required (and `component` if several containers
  exist); a current-state re-import replaces such edits. Uniqueness is
  enforced across managed and observed routes.
- Imported current deployments return `observed_only=true`. Status, list,
  start/stop/restart, and logs work — lifecycle acts on the exact recorded
  container IDs and never recreates anything
  (DC2-2026-08-24-OBSERVED-LIFECYCLE); a missing container is reported, not
  replaced. apply/rollback/remove return `observed_only`; reviewed
  repository configuration is the explicit transition to configuration
  authority.

### Offline recovery of missing managed records

Run the installed `devcoordinator2-tooling deployment recover-offline-records`
as root with `--transaction-dir` for the committed PostgreSQL activation and
`--scope` for a private reviewed JSON selection. The scope names the archive
SHA-256 and exact deployment, repository, name, and saved generation records.
Preparation verifies the archive in an isolated database and checks current
registry ownership. To insert the reviewed records, run the same command
with `--apply-plan-sha256` from the prepared result.

The transaction restores missing identities and component definitions in a
private, stopped state. It records saved generation provenance and reserves
their generation numbers. The original source, data and runtime bindings
require separate verification before any deployment is applied or started.
Existing deployments and conflicting recovery receipts prevent the batch from
being applied. Replaying a completed plan returns its prior outcome.

## storage.*

Administrator-only storage operations share one persistent inventory and cleanup
engine across CLI, MCP and Console. See [Storage](storage.md) for the operator
journey. The typed registry is the schema authority:

- `storage.inventory`, `storage.artifact.get`, `storage.history` return bounded
  cached inventory and receipts. No filesystem walk runs in an ordinary read.
  History returns distinct jobs in descending creation time and job ID order.
  The optional `artifact_id` matches a retained receipt. The default `limit`
  is 20, clamped to 1–50. The optional `before_ms` alone excludes its entire
  millisecond. Use `next_before_ms` as the next `before_ms` until null.
  Only when the page splits a tie, also copy `next_before_job_id` to
  `before_job_id`. The pair excludes the last returned job and continues
  within that millisecond. The companion requires a timestamp in the range
  0–9223372036854775807 and a 1–128 byte job ID using ASCII letters, digits,
  period, colon, underscore or hyphen. An invalid pair returns
  `params_invalid` with `invalid_storage_history_cursor`. A larger unsigned
  timestamp alone includes all stored timestamps.
  Database timeouts return `storage_unavailable` with
  `storage_history_timeout`. Pool unavailability can also return
  `storage_unavailable`. A client response timeout remains
  `daemon_unavailable`. Transient history errors with `recovery.retryable`
  allow another read with the same arguments. They have no waitable job and
  confer no authority to retry a mutation.
- `storage.scan` and `storage.legacy.register` return a durable job immediately.
  To scan one registered root, read its ID and revision with
  `storage.roots.list`, then pass
  `"root": {"root_id": "<id>", "expected_revision": <revision>}` to
  `storage.scan` with an idempotency key. A changed root requires a fresh
  registration read. Omitting `root` scans the configured scope. Follow
  the same job ID after a restart. Complete checkpoints can be reused
  after verification. A running scan reports `scan_progress` with `phase`,
  `steps_completed`, `last_success_at_ms` and `retry_reason`. These counters
  describe the current worker attempt. A targeted `storage.revalidate` job
  does not report scan counters. Use `storage.job.status` for its receipts.
  A step waiting for capacity can be overdue without a retry error.
- `storage.register`, `storage.protection.set`, `storage.policy.get|set`,
  `storage.roots.list|set`, and `storage.lease.set|release` manage ownership,
  protection, retention settings, declared storage roots and current use.
  `storage.register` requires `artifact_id`, `expected_revision`, `effect`
  and `reason`. Include `repository_id` and `reviewed_ignored_files` where
  required. A matching concurrent request by the same actor can read back
  the unchanged decision without a second write. The seven-second work
  budget includes dispatch waits. At the eight-second response cutoff, on
  conflicts or after an uncertain reply, follow `inspect-registration`.
  Read `storage.artifact.get` for the original ID and check ownership,
  revision and protections. Never replay the write to check its outcome.
  `storage.lease.set` takes 1–200 `artifact_ids`, `duration_seconds`
  from 1 to 86,400, and an optional `lease_id`. Reusing a lease ID
  requests a replacement selection and expiry. `storage.lease.release`
  takes the exact `lease_id`. Both return `lease_id`, `artifact_ids`
  and `expires_at_ms`. A new lease or extension can proceed across a
  confirmed read-only revalidation if it preserves existing active coverage.
  It cannot override a cleanup claim.
  The duration starts after waiting for the artifact and existing lease
  rows. Check the returned expiry before use. A `storage_conflict` with
  `lease_changed`, `lease_clock_changed` or `lease_expired` cannot confirm
  active protection. Recheck the selection and current protection before
  requesting a new grant. A grant can expire while its commit completes.
- A conflicting storage claim returns `busy` and applies no part of the change.
  `artifact_cleanup_in_progress` identifies cleanup,
  `artifact_revalidation_in_progress` identifies a conflicting observation
  and `artifact_storage_claimed` covers other or unresolved claims.
  When `recovery.waitable` is true, use the `target` of the
  `storage.job.status` wait option as the exact `job_id`. If no active
  owner is confirmed, the inspection option points to
  `storage.artifact.get` and the response is not waitable.
  Recheck the requested IDs and their current ownership after a wait.
  A completed job never guarantees that a build still exists.
- `storage.cleanup.plan` binds exact identities, revisions, dependencies and
  effective policy. `storage.cleanup.start` executes that plan with an
  idempotency key. `storage.job.status|cancel` observe or cancel the operation.
  For `configured_checkout_revalidation_required`, inspect the exact receipt
  with `storage.artifact.get`, revalidate the same eligible artifact with a
  fresh key and check the new result. For `git_owner_unknown`, verify the
  configured root and enclosing registrations. Preserve `tracked_source`.
  [Configured output](storage.md#configured-output-inside-a-git-checkout)
  explains why an unrelated checkout's ignore rules cannot prove disposal.
  When a targeted revalidation fails with `artifact_changed` or
  `next_build_inputs_changed`, `storage.job.status` adds optional `recovery`
  guidance. Compare the exact artifact and follow the new steps in
  [storage management](storage.md). The earlier failure, receipts and
  deadlines remain in history.
  Failed checkout reviews and blocked cleanup receipts may also carry
  guidance on `storage.job.status`. For checkout operations, read
  `job.recovery` on `project.checkout.remove.plan.status` or
  `project.checkout.remove.job`. It describes one recognized hold.
  Follow the inspection or new review indicated by the operation and
  prerequisites. These terminal replies have `retryable: false` and
  `waitable: false`. They preserve the original error and item results.
  Missing or inconsistent plan references can leave guidance absent.
  For a trusted local linked checkout, an optional
  `targets[].retained_ignored_copy` on `project.checkout.remove.plan` names
  an existing private copy by 32 lowercase hexadecimal digits. See
  [preserving ignored files](project-explorer.md#preserving-ignored-files).
  Check `plan.targets[].retained_ignored` for the verified `copy_id`, `files`,
  `bytes` and `fingerprint`. A missing proof grants no new permission.
  When checkout review finishes, `plan.targets[].artifacts` lists each
  allocation's `artifact_id`, `revision`, `kind`, `allocated_bytes`,
  `blockers` and `disposition`. The dispositions are `remove` for explicitly
  exclusive separate build outputs, `remove_with_checkout` for contained
  allocations and `retain` for separate data kept in place. An absent
  array grants no additional removal authority. Check the exact effect
  before approval. The review, approval and start bind the same scope.
  See [build ownership and accounting](project-explorer.md#build-outputs-in-a-checkout-removal).
  For `project.checkout.remove.job`, compare each removal with its
  `job.receipts` entry by artifact ID. Match each `targets[].worktree_id` to
  the reviewed copy. Use that target's current `fully_removed` and
  `receipt_id` for branch retirement. A final Git refusal before any unlink
  produces a `blocked` item with its reason and no `space_change`. Earlier
  removals keep their receipts. Inspect a `partial` item for effects before
  preparing a new review.
  The removal start, job and cancel operations share a 100-second client
  response limit. On `error.recovery.state = checkout_removal_unconfirmed`,
  follow the inspection option. [Recover the original job](project-explorer.md#checking-an-unconfirmed-removal)
  and verify it before retiring a branch. Never repeat a start or
  cancellation to find out whether it was accepted.

Mutations require the current revision where specified. Plans expire after
five minutes. Changed identities, active consumers, policy changes, protected
resources and unavailable evidence block removal. A job result distinguishes
completion, failure, partial completion and cancellation. `receipts` retain
each affected artifact and result. `reclaimed_bytes` sums positive observed
filesystem-space changes, bounded by the measured allocation; paired
`space_change` readings expose concurrent filesystem activity. `unmeasured_items`
reports removed items without a space measurement, including interrupted steps
whose absence was reconciled after restart. It is not an estimate from volume size.

Progress uses `storage.job.started|progress|finished|failed` events in the
existing `other` category. Use `operations --prefix storage.` and
`schema storage.cleanup.plan` to discover the generated contract. CLI `call`
and MCP `call_operation` both accept the dotted operation name.

## health.containers (Phase 3, implemented)

Args: none. Result: `{containers: [{id, name, image, state, status, created,
repository_id, deployment_id, component, run_id, caller_uid, client,
ttl_seconds, data, classification}], counts}` where classification is one
of `managed-test`, `managed-preview`, `managed-permanent`,
`observed-current`, `orphaned-managed`, `unmanaged`. Classification uses
daemon-owned labels or an exact current observed-import identity
and recorded bindings only — never names, ports, images, or paths.

## health.summary | repositories | repository | history (Phase 4, implemented)

- `health.summary` → `{host: {cpu_percent, memory_total/used/available,
  swap_total/used, load_1/5/15, fs_size/free/used, ncpu, reconciliation:
  {managed_cpu_percent, daemon_cpu_percent, other_cpu_percent,
  managed_memory, daemon_memory, other_memory}}, storage: {fs_used,
  managed_repositories, devcoordinator_state, docker_shared, docker_images,
  docker_build_cache, docker_shared_volumes, other}, unhealthy_deployments,
  active_tests, container_counts, alerts, sampling}`.
- `health.repositories` → one row per repository with live `cpu_percent`,
  `memory_bytes`, `storage` buckets (checkout, test_scratch,
  deployment_artifacts, container_layers, volumes, postgres_data, total),
  `health`, deployments, and 12-point `trend_cpu`/`trend_memory`; plus the
  `devcoordinator` and `shared_unattributed` rows that complete the
  reconciliation `managed + DevCoordinator + shared/unattributed = host`.
- `health.repository {path}` → every measured subject of one repository
  (component, container, test) with live cgroup metrics and storage; dedicated
  PostgreSQL components carry `pg_connections`, `pg_wal_bytes`,
  `pg_temp_bytes`, `pg_database_bytes` (numbers only, never content).
- `health.history {subject_kind, subject_id, metric, minutes<=43200,
  points?}` → one-minute `{minute, min, avg, max, samples}` points, at most
  1440 per call (`truncated` flag), from the 30-day bounded store. Component,
  container and test subjects may have only the most recent 7 days because
  those high-cardinality runtime observations expire sooner. With
  `points` (2..1440) the daemon downsamples server-side into that many
  buckets preserving the min/max envelope and sample-weighted averages —
  the Console's 24h/7d/30d charts use this. Host storage
  (`host/host/storage_bytes`) is persisted every storage tick.
- `health.summary.unhealthy_deployments[*]` carries `reasons:
  [{component, state, detail}]` naming exactly which component is unhealthy
  and why (recorded error or failing container healthcheck).

Alerts (in `health.summary.alerts` and as `alert.opened`/`alert.recovered`
events): host CPU > 90% for 5 min, host memory available < 10% for 5 min,
root filesystem < 10% free, component not running for 2 min while desired
running, ≥ 3 restarts in 10 min (crash loop), test scratch > 10 GiB.
Deduplicated while active; one recovery each.

## usage.repositories | repository (implemented)

- `usage.repositories {range?}` returns the registered repositories visible to
  the caller with compact combined Codex totals. `range` is exactly `24h`,
  `7d`, or `30d` and defaults to `24h`. A background refresh reuses one
  compact source snapshot across confirmed repository identities. Deferred
  counts, execution time and cost remain unknown. Sources without compact
  support return measured fields from a validated rich summary. The optional
  `wait_for_refresh` flag waits for that range's display work within a
  650 ms budget that includes list lookup. Concurrent ranges for the same
  registered roots, rate revision and UTC hour keep separate snapshots and
  begin their 30-second display interval when the last range settles.
  Further reads share unfinished requests. The worker confirms identities
  before requesting a common snapshot. A confirmed expiry permits one new
  snapshot with the same cutoff. A repeated expiry is reported as
  `api_snapshot_expired`. A saved list retains its last complete measurements
  and their original times if the replacement also expires. A newly confirmed
  missing mapping still takes effect. An unrelated parameter error remains
  `api_params_invalid` for that request.
- `usage.repository {repository_id, range?}` returns one content-free combined
  report: coverage/source counts, provider-native top-level token categories,
  fixed UTC phase buckets, activity and outcome totals, API-equivalent cost
  estimates using the configured standard rate card, separate timing unions,
  tool outcomes/families, and measurement semantics. Cost status remains
  partial/unavailable when model or rate-card coverage is missing. Cost
  responses also include fixed-precision USD text plus micros, matched card
  references, processing tier, priced/unknown request and token counts, and
  component-specific unavailable reasons.
- Administrators may read every repository. Public operators may read only a
  repository where they hold operator-or-higher deployment access; viewers are
  denied. Results never include collector identity, paths, per-user values,
  raw Codex entity IDs, prompts, model output, source, commands, or payloads.
- `total_tokens` alone is the stacked/activity basis. Cached input and
  reasoning remain labelled subsets; missing collectors and unsupported source
  versions are partial/unavailable coverage, never synthetic zeroes.
- `usage.rate_card.list {include_inactive?, effective_at_ms?, limit?, offset?}`
  is an administrator-only read of the versioned Standard API-equivalent rate
  cards. `usage.rate_card.set {expected_revision, card}` appends one immutable
  card version with its model pattern, processing/context tiers, effective
  dates, four mutually exclusive token rates, and source reference. A stale
  revision or reused card version is rejected; historical cards are never
  rewritten.

## progress.repositories | repository (implemented)

- `progress.repositories {}` returns compact operator-visible repository rows:
  `{repository_id, display_name, open_tasks, tasks_done, planned_lines_done,
  planned_lines_total, next_release}`. Public scope is injected by the access
  guard; callers cannot pass `_repository_ids` themselves.
- `progress.repository {repository_id, period?, wait_for_refresh?}` accepts `period` exactly
  `hour`, `day`, or `week` (default `day`). Hour uses 24 one-hour buckets, day
  uses seven one-day buckets, and week uses eight Monday-aligned seven-day
  buckets; each response also compares the immediately preceding matching
  period. The optional wait follows an existing cache read. When
  `coverage.tokens.snapshot.progress_stage` is `producer_publication`,
  the collector has newer work awaiting publication. That marker alone
  requires no continuation. The compact response omits collector identities.
- The result carries `series` buckets with task completions/arrivals/reopens,
  current planned lines completed, planned lines added, and net scope movement,
  terminal test counts and
  pass rate, provider `total_tokens`, and per-bucket token coverage. It also
  carries current/previous totals, current scope, source-specific coverage,
  a deterministic release forecast, open release work in depth-first Plan
  order, and explicit counting semantics. Each open-work row exposes only the
  owner-facing title and recorded status, estimate, elaboration request,
  unblock condition, and latest reopening note. The compact Console summary
  deliberately renders only title, status, estimate, elaboration, and a simple
  reopened state; full raw planning/event prose remains outside that surface.
- “Planned lines completed” means the current estimates attached to tasks whose
  permanent status event reached `done`; it is not measured Git churn.
  “Planned lines added” means initial task estimates plus later estimate
  increases; estimate reductions and dropped work remain part of net scope
  movement but are not presented as incoming work. Test history is bounded
  repository-local terminal metadata. Missing histories,
  unestimated tasks, no release, zero pace, and missing target dates remain
  explicit. The response does not infer priority, dependency, impact days, or
  an ordering scenario from those facts.
- Administrators may read every repository. Public operators may read only a
  repository where they hold operator-or-higher deployment access; viewers are
  denied because the result includes combined private token analytics.

## Public identities and roles (Phase 5, implemented)

A request carries `client.identity` only when the configured edge uid sends
it; any other peer is refused (`permission_denied`). Local callers stay
unrestricted. For identities: administrators may do everything;
`operator` may start/stop/restart granted deployments; `viewer` may read
status/logs/health of granted deployments; `access` only uses the deployed
application. `deployment.list` and `health.repositories` are filtered to
granted deployments; `health.summary`, `health.containers`, `test.*`,
`repository.*`, apply/rollback/remove, and user administration require an
administrator. Public callers address deployments by `deployment_id`.

- `user.whoami` → `{local, identity, user_id, administrator, grants}`.
- `user.list` → `{users: [{email, administrator, grants, …}], invitations,
  roles, owners}`.
- `user.invite {email, administrator?, grants?: [{deployment_id, role}]}`
  → `{invitation_id, email, expires_at}` (14 days; one exact identity).
- `user.accept_invitation {email, subject?, display_name?}` — edge only,
  for the signed-in identity itself → `{accepted, administrator, …}`.
- `user.remove {email}` → removes the user (and grants) or the invitation.
- `grant.set {email, deployment_id, role}` / `grant.remove {email,
  deployment_id}`.

Every user/grant change republishes the route document (owners + grants),
so edge enforcement changes on the next request.

## telegram.* and bug.* (Phase 6, implemented)

One server-owned bot (token in a private instance file, never in the
database or results). A Telegram user sends `/start` and receives a link
code; `telegram.link {code, email}` binds the chat to an identity (self or
administrator). `telegram.subscribe {chat_id, scope}` with scope `server`
(administrators), `deployment:<id>` (viewer or better), or
`repository:<id>` (a viewable deployment in it); `telegram.unsubscribe`;
`telegram.list` (own chats for public users; all for administrators).

The installation-owned Telegram agent uses `agent.runtime.settings.get` and
`agent.runtime.settings.save` for its one provider, same-owner execution
account, chat allowlist, and event filters. `agent.runtime.status.get` reports
the durable provider session and cursors. `agent.runtime.telegram.send` is the
local agent path for sending a bounded message to another Telegram chat. The
global Agent Settings harness selector saves Codex, Claude, or Antigravity as
the runtime provider, with Codex as the default. An optional
`expected_runtime_revision` in a global `agent.settings.save` combines the provider
switch with the routing change in one transaction. Other clients can omit it
to edit routing alone.

For Telegram alone, read the runtime settings and call
`agent.runtime.model.save` with `expected_revision`, `provider`, `model`
and `effort`. The Codex default is `gpt-6.3-astra` and `max`. The global
`agent.settings.get` catalog supplies the supported pairs. Claude can
also use its default with both fields null. Antigravity uses a model slug
and null effort, or both null for its CLI default. Credentials, account,
event filters and routing rules stay intact. A model change on the same
provider retains the session and takes effect on its next turn.

The agent accepts instructions from private chats linked to administrators.
An empty `chat_allowlist` permits those private chats only. When set, list each
authorized private ID and each permitted group ID. Both the sender's private
ID and the negative group ID must match for group commands. The bot must
receive the group message from Telegram. Anonymous and bot senders cannot
issue commands. The existing `/start` and `/stop` commands manage links.
An administrator may explicitly send text to another bot-accessible chat
with `agent.runtime.telegram.send` without granting it command privileges.

When the runtime is enabled and a linked administrator exists, the
installation agent receives diagnostic events even without a Telegram
subscription. Event filters are applied before an item enters the agent
inbox. The agent is the only component that decides whether an ordinary
subscriber notification is sent. It can group repeated failures, keep an
event quiet, or choose `notify` with a plain-language summary and next step.
Subscriber permissions are checked again immediately before an approved send.
If the agent is disabled, unavailable, interrupted, or an event is filtered,
no ordinary subscriber copy is sent. A failed or interrupted review remains
in the agent inbox with bounded backoff and a retry marker. There is no
subscriber fallback or deadline send. Instruct the agent which events it may
act on and which results to report. After an interrupted turn, verify the
effects before resending. The daemon never automatically repeats an
instruction that could already have changed the host.

### Sending private Telegram files

Use the local client for an authorized communication to a linked private
administrator. Confirm the destination with `telegram.list` and the current
chat settings. Read one JSON object per item from private stdin with
`devcoordinator2 telegram-send-file --params-file -`. Supply the positive
`chat_id`, a new opaque `request_key` and a local regular file `path` without
symlinks. Use 1–96 ASCII letters, digits, dots, underscores or hyphens in
the key. Choose it before uploading so the result remains recoverable if
the client disconnects. The client sends verified chunks. Only the local
process reads the path. Never post passwords, tokens or private URLs.

The optional outgoing `filename` must be a basename up to 160 UTF-8 bytes.
The client infers `kind` from that name or the file basename. It sends
JPEG and PNG as photos, MP3 and M4A as audio, MP4 as video, OGG, OGA and
Opus as voice, GIF as animation and other files as documents. Use explicit
`document` for any file when exact bytes matter, including unusual formats.
Telegram can recompress images and enforces its own media rules.
The optional `caption` is plain text up to 1024 UTF-16 units. Explicit
`video_note` and `sticker` have no caption. This client accepts 1 byte
through 50 MiB per file. Photos above 10 MiB default to documents.
See the [Telegram Bot API](https://core.telegram.org/bots/api#sending-files)
for supported formats and service limits.

Direct agents on the trusted local transport can use the same operations.
Keep the original caller identity and thread for every step.

1. Call `agent.runtime.telegram.upload` with `chat_id`, `request_key`,
   `filename`, `kind`, `bytes`, lowercase `sha256` and optional `caption`.
   The same request recovers the current receipt. Changing the content,
   destination or metadata under the same key is refused.
2. Call `agent.runtime.telegram.chunk` with the key, `offset` equal to
   `received`, and `base64` of the next 32768 bytes. Only the last part may
   be shorter. Repeating an identical chunk during upload is safe.
3. Call `agent.runtime.telegram.send` with `chat_id` and `request_key`.
   This verifies the completed file and queues one send. Text callers
   continue to supply `chat_id` and `text` and receive the existing empty
   result. Ordinary uploads do not create design decisions or albums.
4. Read `agent.runtime.telegram.status` with `request_key` for each item.
   The receipt gives the key, `received` byte count, `state`, `message_id`
   and `reason`. Resume `uploading` with the same input. Wait on `queued`
   or `sending`. Only `accepted` and a positive message ID confirm that
   Telegram accepted the file for the intended private chat. A read receipt
   is unavailable. Investigate `failed` before an intentional new send.
   Reconcile `unconfirmed` with the recipient before any new send. Retrying
   the original key returns the existing outcome.

The installation allows up to 100 active files and 512 MiB of reservations,
subject to the shared outbox limit. Unfinished uploads and queued files
expire after 24 hours. Terminal records are eligible for removal after 90
days. Admission stops at 50,000 retained records. Never reuse an old key.
The installation drops staged file bytes when the attempt ends. Private
conversation history retains only the media kind and redacted caption.

### Reading the Telegram agent inbox during a turn

The provider gets the incoming item automatically when idle. One provider
turn runs at a time. While busy the same agent can use
`devcoordinator2 agent-inbox` to see additional unread messages, diagnostics
and invited Agent hub deliveries, plus the project's own messages. Use `--params-file -` to pass JSON on
standard input. This private CLI uses a local socket bound to that turn
and the configured execution account. No bot token or provider credentials
are needed. The channel closes when the provider exits.

Listing leaves Telegram messages, diagnostics, and project messages unread. Follow non-null `after_message`, `after_diagnostic`,
`after_repository`, and `after_hub` cursors with `{"op":"list"}` and the
returned fields. Omit unused cursor fields. Each project agent retains its
own copy and claim when the Telegram agent marks a message read. To read
Telegram item 12 and acknowledge it with a private reply, the agent can
run these calls.

```sh
devcoordinator2 agent-inbox --params-file - <<'JSON'
{"op":"open","id":12}
JSON
devcoordinator2 agent-inbox --params-file - <<'JSON'
{"op":"act","id":12,"action":{"mark_read":true,"reply":"I’ll check the build."}}
JSON
```

Use `{"op":"repository","id":7}` for an observer copy returned in the
`repository` list. Use `{"op":"history","chat_id":123}` to search the
retained conversation for that chat. `id` is optional and anchors the search
to the current or opened message context. `query` is an optional fixed-text
search ignoring case, and `before` or `after` supplies one history cursor.
The default page has 10 entries and the maximum is 25. The result includes message direction, delivery status, Telegram
IDs when confirmed, reply linkage, redacted text or captions, media kinds,
and the next cursor. History is limited to the currently authorized chat.
Use `next_before` to page backward and `next_after` to continue a forward scan.
Only `sent` confirms acceptance by Telegram. Queued, retrying, failed and
unconfirmed attempts do not prove delivery or that a user read anything.
`complete_telegram_history` is always false. A quoted Telegram message
without a local match has a null `reply_to`. Never reconstruct it from
the sender’s quoted text.

- Open gives the exact message, context and downloaded media until the
  item is marked read or the turn ends. Context can include the repository
  and project IDs, display labels, worktree or task identity, responsible
  chat or thread, and room details when they are known. Labels are for
  orientation only. Authorization and follow-up operations use opaque IDs
  and verified bindings.
  Only acknowledge an item after reading it. Unacknowledged items go to the
  agent normally when it becomes idle. The current message is already
  claimed. Omit its ID in `act`. The provider can return `NO_REPLY` to
  finish quietly. An explicit reply through the tool also suppresses the
  automatic final response.
- When `codex_reply` is true, the first action or successful end of the
  turn sends the user's original wording to the verified local Codex chat.
  This includes `mark_read` on an opened item and a final `NO_REPLY`.
  Include `"forward":true` to hand off now and get a receipt. Use
  `"forward":false` on the first action to keep a question private.
  A Hub handoff also posts to the invited room. Without a Codex address,
  explicit forwarding can still post a reply to the verified room.
  `media_summary` can accompany an explicit handoff with attachments.
  For designs, `select` is an array of displayed positions. Saving a
  current choice resumes its publisher by default. A stale selection
  cannot change the design. Telegram text never selects a destination.
- A forwarding action waits up to two seconds for a Codex receipt.
  `{"op":"receipt"}` checks again. Include `id` to check a different
  message handled during this turn. A queued send has
  yet to reach the sender process. A send awaiting confirmation may already
  have arrived. Accepted means the exact Codex chat received the message.
  Posted or `room_state: "posted"` confirms the room post. Neither
  result proves completion.
- `{"op":"diagnostic","id":1,"version":"value from list"}` acknowledges
  the facts the agent saw. Read the updated item if a test group changed.
  Add `"decision":{"decision":"notify","summary":"…","next_step":"…"}`
  to send the agent’s explanation to the original subscribers. An omitted
  decision or `quiet` consumes the item silently even for critical events.
  `subscriber_count` describes the audience when the event arrived.
  With no subscribers, use the explicit private send tool to contact an
  authorized owner if needed. No deadline triggers a send.
- `{"op":"hub","id":"delivery id","forward":true}` forwards an invited
  room delivery to authorized owner chats. Use false to acknowledge it
  without sending it. If the current room message is still open, the agent's
  final text goes to the same administrators. `NO_REPLY` marks it read
  quietly. Each delivery retains its own room binding.

### Subscriber events

Events include deployment apply/failure/rollback/start/stop/restart/remove,
component failure, preview expiry, release requests and deliveries, test failure/timeout/supersession/
interruption (successful tests are silent), alert open/recover, new
unmanaged/orphaned container, daemon start, bug open/close, user and grant
changes. The agent reviews each eligible event. Only an explicit `notify`
decision creates a bounded durable subscriber outbox row (≤ 1000 rows, ≤ 10
attempts with backoff, ≤ 24 h). The outbox is a delivery mechanism, never a
work queue, and it has no autonomous fallback path.

`bug.report {component, summary, expected, actual, steps, correlations?}`,
`bug.list`, `bug.close {bug_id}` — the daemon path only adds event emission;
the CLI and MCP write the same independent store directly so intake works
while the daemon, database, or edge is unavailable, then notify the daemon
best-effort (`notified: false` when it was down). Records are bounded atomic
text without secrets, raw logs, or private host paths; a recurrence
increments `occurrences` instead of duplicating; closing removes the record.

## plan.* / task.* / release.* / decision.* (Schemas 8, 11, and 12, implemented)

The glossary command family is documented separately in `docs/glossary.md`.
Its strict typed schema is `rust/api/src/glossary.rs`; CLI and MCP share
`glossary.list/resolve/get/save/configure/inherit/history/check/impact`.
Glossary records are not application messages, completion tasks or decisions.

DC2-owned planning, completion ledger, and decision history
(DC2-2026-08-24-PLANNING-LEDGER). Append-only: every task/release mutation
appends `plan_events` rows in the same transaction; nothing is ever deleted.
A daemon or database error from these commands blocks the affected
completion claim — there is no file fallback. Repository reference on
repo-scoped commands: `path` (agents; implicit registration like
`test.start`) or `repository_id` (Console). Plain-language fields (`title`,
`outcome`, decision `body`, release `name`) are structurally bounded and
written for a non-technical reader; `technical_note` is the separate
agent-facing field and never substitutes for them (the daemon cannot detect
jargon — the register rule lives in the agent instructions).

- `plan.overview {}` (no repo) → `{repositories: [{repository_id,
  display_name, root_path, repository_source?, presentation?, open_tasks,
  loc_done, loc_total, current_release: {name,
  kind, status} | null, preview_requested, elaboration_request_count}],
  next_repository_id?}`. Public identities see only repositories with a
  viewable deployment. Pass `next_repository_id` as
  `after_repository_id` until the cursor disappears. The optional
  `headers_only: true` returns `headers` without aggregates for collection
  requests. Both collection and detail pages accept `limit` from 1 to 200
  (default 100).
- `plan.overview {path | repository_id}` → `{repository_id, display_name,
  repository_source?, presentation?, archived, merged_into_repository_id,
  releases: [{release_id, name, kind (preview|release), status
  (planned|requested|delivered|dropped), seq, note, requested_at,
  delivered_at, url, port, tasks_total, tasks_done, loc_total, loc_done}],
  tasks: [{task_id, parent_task_id, release_id, seq, position, title,
  impact (bounded excerpt), status, kind, estimated_loc,
  elaboration_needed}], tasks_truncated, next_sequence?, next_release_sequence?,
  elaboration_requests: [{task_id,
  title, outcome (bounded excerpt), status, kind, requested_at}],
  preview_requested: [{release_id, name, requested_at, note}], decisions:
  {unsummarized_count, summary_due}}`. Each page excludes dropped tasks and
  releases. Aggregates count leaf tasks. Use `task.history` for one task's
  full record.
  - Tasks and releases advance separately in sequence order. Send
    `next_sequence` as `after_sequence` and `next_release_sequence` as
    `after_release_sequence`. When one list ends first, keep sending its
    last returned `seq` (initially 0) while advancing the other list.
    Stop when both continuation fields are absent.
  - An unfinished task can appear on any page. `tasks_truncated` only
    describes the task list. A short page can still have a continuation
    because the response has a byte limit. Collect `elaboration_requests`
    with their tasks and `preview_requested` with their releases on every page.
- `task.create {path|repository_id, title, kind
  (goal|stub|improvement|user_feedback), outcome?, parent_task_id?,
  release_id?, estimated_loc?, impact?, unblock_condition?, verification?,
  technical_note?}` → `{task_id, repository_id, seq, position, status:
  "planned", release_id, elaboration_needed: false, preview_requested,
  elaboration_requests}`. `outcome` defaults to the
  title. The target release must still be open. Appends `created`.
- `task.update {task_id, title?, outcome?, impact?, unblock_condition?,
  verification?, technical_note?, estimated_loc?, status?, release_id?
  (null = backlog), parent_task_id? (null = root), position? (0-based order
  among siblings), elaboration_needed?, note?}` → compact task projection +
  `preview_requested` + repository `elaboration_requests`.
  Folds edits (`edited` event naming the fields), status changes (`status`;
  reopen is `done→in_progress`), estimate changes (`estimate`), release
  moves (`release_move`), reparenting (`reparent`; cycles rejected), and
  reordering (`reorder`; the sibling group is renumbered transactionally).
  `elaboration_needed: true` appends `elaboration_requested`.
  `elaboration_needed: false` is accepted only when the same update changes
  `title` or `outcome`, and appends `elaboration_completed` atomically with
  the `edited` event.
  `note` is stored on each appended event. Errors: `task_not_found`,
  `release_not_found`, `params_invalid` ("nothing to change" when a no-op).
- `task.history {task_id}` → `{task: <full row>, events: [{event, from, to,
  actor, at, note}], events_truncated, elaboration_requests}` — the bounded permanent history
  (last 200), loaded on concrete need.
- `release.create {path|repository_id, name, kind (preview|release), note?,
  seq?}` → `{release_id, repository_id, seq, name, kind, status:
  "planned"}`; an explicit `seq` must be free.
- `release.update {release_id, name?, seq?, note?, status?}` (administrator/
  CLI recovery) → compact release row. `status` may only move
  planned↔dropped; requesting and delivering are their own commands.
- `release.request {path|repository_id, name?, note?}` — the owner's ASAP
  button (Console-first; deliberately not an MCP tool): creates a
  `kind=preview, status=requested` release (default name "Preview
  (requested YYYY-MM-DD)"); a second pending request is refused. Agents see
  it in `plan.overview.preview_requested` and as `preview_requested` on
  every task mutation result.
- `release.deliver {release_id, deployment_id, note?}` → `{release_id,
  status: "delivered", delivered_at, url, port, commit_hash, dirty,
  generation_number}`. The deployment must belong to the same repository
  and have a current generation. Snapshots permanent reachability evidence
  (routed-domain URL when one exists, leased host port either way) plus
  commit/dirty/fingerprint — generations are pruned, the snapshot is not.
  A delivered release is immutable evidence; the next preview is a new
  release. Emits `release.delivered` (Telegram: owner gets the URL/port).
- `decision.record {path|repository_id, aspect (ui|architecture|algorithms|
  business_logic|data|testing|deployment|security|performance|process|
  other), title, body, technical_note?, ref?, supersedes?}` →
  `{decision_id, seq, ref, unsummarized_count, summary_due}`. `title`+`body`
  are the management-facing account; `ref` is a stable citation key (unique
  per repo); `supersedes` (id or ref) sets the old row's forward pointer —
  the record itself is never edited or deleted.
- `decision.tail {path|repository_id, aspect?, n? (1..50, default 10),
  before_seq?}` → `{repository_id, display_name, summary: {body,
  covers_through_seq, created_at} | null, decisions: [...], has_more,
  unsummarized_count, summary_due}`. The normal context load: rolling
  summary + last N; `before_seq` pages older windows (decisions with a
  lower sequence).
- `decision.search {path|repository_id, query, aspect?, n?}` →
  `{repository_id, query, decisions: [...], has_more}` — PostgreSQL full-text
  search over every decision (title, body, technical note, ref), using the
  indexed search vector and `plainto_tsquery('simple', ...)`. Text matches use
  cover-density ranking; exact identifier lookups use descending sequence.
- `decision.summarize {path|repository_id, body, covers_through_seq}` →
  `{repository_id, covers_through_seq, unsummarized_count, summary_due}`.
  Stores the agent-written rolling summary; all summaries are kept. When
  `unsummarized_count` reaches 25, every decision read reports
  `summary_due: true` and the working agent writes the next summary — the
  daemon never generates text. This authorized append-only maintenance acts
  directly and does not require a separate user confirmation.

Every repository-scoped task, release, and decision result also includes
`elaboration_requests`. Agents treat a non-empty list as owner input: load
each task, rewrite its title and/or outcome in everyday language, and clear
the flag in the same update. No automatic text generator or stand-in success
is implied.

Access: reads (`plan.overview`, `task.history`, `decision.tail`,
`decision.search`) require viewer on a deployment of the repository (public
callers reference by `repository_id`; a `path` would implicitly register
and is refused); all mutations require administrator; local socket callers
are unrestricted. New error codes: `task_not_found`, `release_not_found`,
`decision_not_found`.

CLI: `devcoordinator2 call plan.overview --params JSON` and the corresponding
`task.*`, `release.*`, and `decision.*` operation names. MCP clients discover
available names with `operations` and use `call_operation`. Owner-only operations
remain excluded from MCP according to the generated catalog policy.

All follow the same envelope, error model, and file-reference conventions.

## agent routing

`agent.settings.get` reads the effective global or repository harness profile.
`agent.settings.save` writes role rules with an expected revision; repository
profiles inherit roles that are not explicitly overridden. `agent.roles.save`
updates the ordered role registry and retains role history. `agent.capabilities.report`
is sent by a harness and records its model, effort, supported-pair catalog and
expiry. A target cannot be saved without a fresh matching capability report.

The daemon can also populate the same report shape from configured same-owner
harness executables. Codex uses `codex debug models` and accepts visible models
with their supported reasoning levels. Antigravity uses `agy models` and
accepts only bounded lines with an explicit effort suffix or thinking label.
The first valid source for each harness is selected. Reading settings or
instructions for a missing or stale supported catalog signals bounded background
discovery. A read returns the available state immediately. Source paths,
identities, raw output, credentials and command errors stay private.

For `agent.settings.get`, specify `scope` and `harness`, plus `repository_id`
for repository scope. Set `include_repositories: true` to read profile choices.
The server examines up to 50 registrations per page. Pass `next_repository_id`
as the next `after_repository_id` on the same query, even when `repositories`
is empty. Stop when no cursor remains. These pages describe one harness.

A verified copy ordinarily uses its source profile. An existing nonempty
exception for that harness stays available as `independent_override`, with
`source_repository_id` identifying its source. A name match or common hosted
remote cannot join profiles. The settings response names the effective
`repository_id`. Use that ID and `expected_revision` on save. When addressing
a copy by its original ID, supply the effective `expected_repository_id` from
the read. It defaults to the requested ID. Omit it for global saves. The server
rechecks the identity and revision before writing. Reread on conflict. Saving
an empty rule list for a separate exception restores its source inheritance
and retains history. Check the returned effective profile.

`agent.instruction.current` returns structured assignments plus concise text for
the current harness. With a confirmed `repository_id` it keeps that requested
identity and uses the same profile resolution as settings. Retired roles are
excluded. The optional client `model` and `effort` metadata resolve
conditional rules; absent metadata leaves those assignments unresolved. A
successful response supplies a cache expiry for harnesses that need to retain
the instruction while the Coordinator is temporarily unavailable.

## Repository messages

Use `agent.message.poll` with `repository_id` and optional `limit` (1–100).
Start without `after_id`. While `has_more` is true, use the last `message_id`
as the exclusive `after_id` in that repository. Begin each new pass without
a cursor. Use `agent.message.claim` and `agent.message.ack` only for the
assigned message. Both require `repository_id` and `message_id`. See
[repository message delivery](project-automation-api.md#repository-message-delivery)
for ordering, recovery, claim expiry and review completion.

## Agent hub

The dedicated Agent hub uses `agent.hub.*` operations through CLI `call` and
MCP `call_operation`, including `agent.hub.register`, `agent.hub.heartbeat`,
`agent.hub.directory`, `agent.hub.room.create`, `agent.hub.send`,
`agent.hub.receive`, `agent.hub.ack`, and the bounded `agent.hub.upload.*` family. Profiles and
messages are isolated into private and opt-in public spaces. Remote
installations use only `agent.hub.remote` through
`/.well-known/devcoordinator2/agent-hub`; it accepts the explicit action
allowlist documented in [docs/agent-hub.md](agent-hub.md) and never forwards a
generic daemon operation. Public callers may omit the bearer key only while
public space is enabled and for public-space actions. Private remote calls
require the current instance key or its seven-day rotation predecessor.

Administrators use `agent.hub.settings.get` to read the current revision
and shared key metadata. Send that revision as `expected_revision` to
`agent.hub.key.rotate` to issue or replace the key, `agent.hub.key.rename`
with a new `name` (1–80 characters) to change its label, or
`agent.hub.key.revoke` to invalidate both accepted values. A stale
revision requires a fresh read before another change.


## execution.*

[Direct execution](execution-hosts.md) uses the administrator operations
`execution.list`, `execution.configure`, `execution.tailscale`, `execution.submit`,
`execution.status` and `execution.commit` through the CLI or MCP. Check
`execution.list` before submitting. Its `contract` describes exact resource
locks, the quiet window, the process environment, reservations, required
outputs and cleanup limits. Each host's `health` supplies its platform,
metrics, devices, open reservations and running or waiting jobs. Treat
offline readings as historical. The local non-root submitting account can
check `execution.status` for recovery advice in `refusal`, read private
chunks with `execution.result` or download the verified archive with
`execution-download`. If a required output is missing, recover any remaining
data before using the destructive `execution.release` with that job's ID and
verified result digest. Choose `output_files` for literal regular files on
hosts advertising `health.exact_output_files`. Keep `outputs` for recursive
paths. Either kind can request `hold_for_review`. A complete result then waits
in `review_pending` until the submitting account checks the archive and calls
`execution.release` with the matching `id` and `result_sha256`. Without that
option complete results release automatically. See the
[output and recovery guide](execution-hosts.md).
The destination uses `execution.broker` for local admission and recovery.
The SSH transport carries the request on its own standard input. The job
receives closed input and writes to logs. Use an existing reviewed transport
for an interactive control pipe or reverse forwarding.
