# Local Unix-Socket JSON Protocol

Version: `protocol: 3`. One generated request/response/data contract serves
the CLI, MCP server, and Console API. The committed JSON Schema 2020-12 bundle
is `contracts/devcoordinator2-v3.schema.json`; `contract-commands.md` explains
the domain operations.

Automation clients use the [review and delivery evidence API](project-automation-api.md).
Coordinator owns review schedules, escalation and completion receipts. Runtime
alarms deliver reminders; they do not complete reviews or own review workers.
The generic CLI is `devcoordinator2 call <operation> --params JSON` (or bounded
`--params-file FILE`, with `-` for stdin). `operations --prefix PREFIX` and
`schema <operation>` are local catalog reads. MCP exposes `operations`,
`operation_schema` and `call_operation`; the edge consumes generated operation
metadata from that same Rust catalog. No v2 fallback is retained.

## Transport and framing

- Unix stream socket. Default path `/run/devcoordinator2/daemon.sock`,
  overridable via instance configuration (`docs/instance-configuration.md`).
- If a local client receives `EPERM` while creating or connecting a socket, it
  submits the identical envelope through the daemon-owned file bridge at
  `DEVCOORDINATOR2_SANDBOX_BRIDGE_DIR` (default
  `/tmp/devcoordinator2-bridge`). This transport is for socket-denying
  sandboxes; it does not add a TCP listener or a second authorization model.
- Socket mode 0666, owned by root and the daemon client group
  (DC2-2026-08-24-OPEN-LOCAL-ACCESS: every local Unix account is a trusted
  caller, connectable even from sandboxes whose user namespace maps the
  client group away; the group remains for organizational ownership only).
  The kernel peer credentials (`SO_PEERCRED`: pid, uid, gid) are read on
  accept; the **uid is the physical caller identity** for every request. Only
  the exact configured edge uid may add a signed-in public e-mail identity;
  every other body identity assertion is rejected.
- One connection carries exactly one request and one response, then closes.
  UTF-8 JSON, single line, terminated by `\n`. `event.wait` may remain open
  until an authorized event or filter deadline is due; its caller keeps the
  write side open so disconnect can cancel the subscription.
- Once the daemon accepts and begins a mutation, client disconnect or a lost
  response does not cancel it. The daemon completes the observable operation;
  the client re-queries status. Deployment mutations remain mutually exclusive
  and conflicting actions return `busy` while the original operation runs.
- If the socket closes with zero response bytes or the bridge publishes an
  empty response file, the CLI and MCP report `daemon_unavailable`. For an
  ordinary read, retry the same query after recovery. Reconnect passive
  waits with the original identity. For a submitted write or a checkout
  receipt, inspect the outcome before taking further action. The client
  never repeats a request because its response is missing. Nonempty malformed,
  oversized, mismatched and unsupported replies remain protocol errors.
- Limits: request ≤ 65536 bytes, response ≤ 262144 bytes. Server request-read
  timeout is 5 s and response-write timeout is 10 s. Ordinary clients use a
  10-second response deadline. `event.wait` has no client response deadline
  beyond its per-filter deadlines and is still one bounded response, never a
  stream, session, or pipeline.
- The CLI, MCP, sandbox bridge and edge allow 100 seconds for a
  `project.checkout.remove.start`, `project.checkout.remove.job` or
  `project.checkout.remove.cancel` response. Each can verify current
  removal receipts. This allows three sequential 30-second Git listings
  plus the ordinary exchange time. The read and mutation pools stay
  separate. Longer batches can still time out. [Inspect the original
  job](project-explorer.md#checking-an-unconfirmed-removal) before taking
  further action.
- The edge reports socket failures and malformed JSON with safe diagnostics
  that omit the socket path and raw response. A valid daemon refusal keeps
  its original error and recovery guidance.

File-bridge requests are atomically published as private `0600` files named
with the request id. The daemon claims each request once, derives the local
caller UID/GID from the claimed file, validates the protocol envelope, and
publishes a private response file owned by that caller. Responses are removed
by the client or bounded daemon cleanup. A processing file left by a daemon
restart receives a `daemon_unavailable` response; accepted mutations are
re-queried rather than replayed.

## Admission and maintenance isolation

The daemon admits at most 16 ordinary request workers and four long-operation
workers, with eight bounded wait-preparation slots. Overload returns `busy`
before execution. Accepted mutations retain their permit until the real operation
finishes, including after client disconnect. Passive waits release preparation
capacity after registering their subscription. At most 256 sockets are retained.

Read, write, and maintenance connections have separate bounded pools (8/4/2).
Two maintenance workers use a 32-entry priority queue with FIFO ties, persisted
leases/cursors/retry state and cooperative cancellation. A transaction ends at
each batch. History retention and filesystem discovery do not run on request
workers. Explicit bounded reminder lookup and native alarm registration preserve
agent delivery without generating reminders inside unrelated requests.

Collection endpoints return continuation cursors; callers must follow them to
claim complete coverage. Repository pages also include per-repository worktree
cursors. Plan detail has independent task and release sequence cursors.

For repository navigation, `plan.overview` with `headers_only: true` returns a
bounded `headers` collection with repository identity, presentation and source
grouping, without calculating or returning Plan totals. This mode accepts no
repository ID or path and uses the usual repository cursor and viewer access
filter. The default overview still returns full aggregates; scoped detail also
includes saved presentation and source grouping.

## Request

```json
{
  "protocol": 3,
  "id": "<client-generated opaque string, echoed back>",
  "operation": "test.start",
  "params": { },
  "client": {
    "kind": "codex",
    "session": "<optional task id>",
    "model": "<optional current model>",
    "effort": "<optional current effort>",
    "identity": "<edge-only signed-in e-mail>"
  }
}
```

- `client` is descriptive attribution only (`codex`, `claude`, `cursor`,
  `antigravity`, `human`, `other`, `edge`); only the edge identity assertion
  has authorization meaning, after peer-uid verification.
- `model` and `effort` are optional current-runtime metadata. They are used by
  `agent.instruction.current` for conditional routing and are never inferred
  when absent.
- Unknown envelope or operation-parameter fields are rejected. Protocols 1 and 2 are
  rejected with `protocol_unsupported` and is never translated or executed.

## Response

Success: `{"protocol": 3, "id": "…", "ok": true, "data": { }}`

Failure:

```json
{
  "protocol": 3, "id": "…", "ok": false,
  "error": {
    "code": "test_start_failed",
    "message": "<one sentence>",
    "detail": "<bounded diagnostic, ≤ 4096 bytes, may be empty>"
  }
}
```

Failures may include an optional `error.recovery` object. It is a bounded,
typed description of the current state and safe choices: `class`,
`retryable`, `waitable`, `safe_to_continue`, related identities, and ordered
`options` with an action, operation, effect, cost, risk and prerequisites.
The daemon leaves refused operations intact. A recovery option can name a new
operation even when `retryable` is false. Follow an admitted cleanup job
through queue delays and late revision checks. Its original `plan_id` and
any `refreshed_plan_ids` describe one job. After a terminal refusal for an
expired plan, request a new review of the unresolved items with the original
grouping. Preserve every completed receipt and inspect partial effects.
For a changed revision, read the current record and compare the intended effect.
Never transfer an expired approval to a new plan. For stale retry evidence, run
the same valid diagnostic selection afresh. A fresh request never overwrites the
rejected operation or counts as release proof. `params_invalid` additionally returns bounded
`field_errors` and an example shape. `wait_deadline_reached` reports the last
observed state and never means that the requested transition succeeded.

## Error codes

Codes use stable snake case. Use the typed recovery details to distinguish
contention, invalid requests, conflicts and terminal refusals.

| code | meaning |
|---|---|
| `protocol_invalid` | malformed JSON or invalid/missing envelope fields |
| `protocol_unsupported` | protocol is absent or is not version 3 |
| `request_too_large` | request frame over 64 KiB |
| `operation_unknown` | operation is not in the exhaustive registry |
| `params_invalid` | parameters fail the generated operation schema |
| `cursor_stale` | event/log cursor is older than retained history or ahead of its journal |
| `busy` | bounded wait or mutation admission is full |
| `wait_deadline_reached` | a typed wait reached its caller-supplied deadline without success |
| `repository_not_found` | path is not inside a registered/registerable Git repository |
| `repository_config_invalid` | `.devcoordinator.toml` fails validation |
| `repository_archived` | repository is historical; response names its active replacement when present |
| `repository_archive_blocked` | open work, live resources, or invalid replacement prevents archival |
| `worktree_busy` | The worktree slot is occupied or another request holds the start lock. Follow the named wait and preserve the original selection. |
| `test_not_found` | no current test run for the worktree |
| `test_evidence_expired` | the exact retained visual run is unavailable under current retention |
| `test_evidence_not_found` | the requested screenshot identity is absent from that run |
| `test_evidence_tampered` | the screenshot no longer matches its recorded size, dimensions, or SHA-256 |
| `test_artifact_expired` | the exact retained artifact run is unavailable under current retention |
| `test_artifact_not_found` | the requested check, tree, or file is absent from that run |
| `test_artifact_tampered` | the retained manifest or file no longer matches its recorded identity or SHA-256 |
| `test_start_failed` | terminal launch failure (never `queued`) |
| `tests_draining` | a normal Coordinator upgrade has closed test admission; never queued |
| `unit_stop_failed` | prior unit would not stop / cgroup not proven empty |
| `task_not_found` | no ledger task with that id |
| `release_not_found` | no release with that id |
| `decision_not_found` | no decision with that id or ref |
| `internal_error` | unexpected daemon fault (bounded diagnostic in `detail`) |

## Result conventions

- Results are typed operation data. Private host paths and unrequested raw
  evidence are omitted; bounded log, screenshot, and artifact chunks require
  their dedicated exact-reference operations.
- Mutation success means the requested observable state was reached.
  For instance, `test.start` confirms execution even when the process has
  already finished. On an unconfirmed start with a run ID, inspect the
  recorded result through `test.status` before submitting another request.
- Timestamps are UTC ISO-8601 with seconds. Sizes are byte integers.
- IDs are opaque strings with stable one-letter prefixes
  (`r` repository, `w` worktree, `t` test run, `d` deployment,
  `p` plan task, `v` release, `n` decision — see `database-ledger.md`).
- `event.wait` returns only typed, bounded, authorization-filtered event
  metadata or heartbeat-due entries. It never returns raw logs, secrets,
  private paths, agent/task orchestration state, or an instruction to act.

### Historical task discovery and process admission

`task.search` accepts a repository `path` or `repository_id`, optional `query`
and `status`, `limit` (1–50, default 50), and `after_sequence` (default 0).
Its compact `tasks` include every state, including `dropped`; pass the returned
`next_sequence` as `after_sequence` for the next page. `task.history` retrieves
one matching task's full history. The active `plan.overview` is unchanged.

Check and case reports may include `execution`: current waiting, admitted,
executing and finished leaf counts; first queue, admission and process-start
UTC epoch milliseconds; last finish time when no process remains active; and
accumulated `capacity_wait_ms` and `process_duration_ms`. A fan-out check sums
per-process durations, so these totals can exceed elapsed wall time. The
ordinary check duration starts with its first actual process. Historical
reports may omit this additive observation. `capacity_wait_count` includes
requests currently waiting, as well as completed admission waits.

Terminal test summaries expose optional `report_issue`: `missing`, `invalid`,
`unreadable`, `identity_mismatch`, or `incomplete`. This reason never contains
report payloads. Partial check results remain available and all interrupted
children have terminal status. A valid partial report from a stopped executor
also yields a diagnostic retry receipt for failed, timed-out, or cancelled checks;
the original report bytes are retained, and the retry cannot establish readiness.
Existing terminal snapshots are reconciled when read. An explicit retry may
recover its missing receipt from the exact matching stopped current run's report;
a report from another run cannot supply that evidence.

A mixed Compose component waits for safe finite siblings to settle even if
another finite service exits unsuccessfully. Cancellation and the declared
readiness deadline still stop the operation. To retrieve retained results after
an unsuccessful apply, declare the evidence service in `independent_services`
and call `deployment.start` with the exact `deployment_id` and
`component: "<component>/<evidence-service>"`. This starts the existing evidence container
without rerunning the finite calculations; the failed apply remains failed.

`test.list` returns compact current-run summaries and a `next_worktree_id` cursor.
Pass it as `after_worktree_id`, with optional `limit` (1–50), for the next page.
An optional `repository_id` restricts the scan to that exact registered repository.
To retrieve the current summary for a selected worktree, provide both its
physical `repository_id` and its exact `worktree_id`. Omit `after_worktree_id`.
This lookup returns at most one run with a null continuation cursor. A
mismatched pair or a registration with no current summary gives an empty
`runs` array. The existing server administrator requirement still applies.
Each page bounds both the worktrees inspected and the returned summaries. A page
can therefore contain no runs and still have a continuation cursor; continue
until the cursor is absent, rather than treating an empty page as completion.
Pages stay below the response budget; list rows include up to eight checks and
omit case streams and detailed failure payloads. Truncation flags remain explicit.
Use `test.status` for one current run's details. Console follows list cursors and
shows the initial scoped results before loading later pages. It loads additional
check details when their disclosure opens.

The page spends at most four seconds waiting for optional screenshot summaries.
Current and earlier evidence can finish independently. If storage is still busy,
the current run stays visible. A current `visual_evidence.error_code` of `busy`
means the counts are unknown. Retry the list to check again. A missing retained
run instead reports `test_evidence_expired`, and an invalid manifest contributes
to `issue_count`. Counts include distinct images whose current file size and PNG
dimensions match. Opening an image still requires a full digest check.

`earlier_visual_evidence` identifies the newest preceding run with readable
screenshots. If the history search was deferred, the row contains
`earlier_visual_evidence_error_code` set to `busy`. Unreadable history metadata
reports `test_log_unavailable`. When the search completes without a match,
both earlier fields are omitted. A known run remains addressable through
`test.evidence.get` and `test.evidence.image` independently of the list.
