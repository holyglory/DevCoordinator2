# Requirements and Acceptance Criteria

Derived from the product handover (local document, untracked). Tags are
stable and cited by tests and the acceptance checklist. Phases refer to the
development sequence (0–8). This delivery implements Phase 0 + Phase 1;
requirements owned by later phases are recorded here so the foundation does
not contradict them.

## Project independence

- **REQ-CORE-01** (2026-12-22) Apply the same rules to every project.
  Use explicit registration, approved settings, capabilities and verified
  facts. Never use a particular project's identity or folder naming convention
  to assign ownership or grant an exception. Verify equivalent behavior across
  unrelated names and locations and separation of lookalike resources.

## Tests (REQ-TEST)

- **REQ-TEST-01** (revised 2026-12-17) The daemon admits a start or retry,
  attaches to matching work or returns a typed refusal. There is no queued
  run. Connected clients preserve different requests through bounded waits for
  the slot or admission and continue without holding admission capacity.
  An elapsed deadline, a lost connection or a refusal cannot certify a launch.
  Report `running` only after the system manager has invoked the command
  under the expected execution account. Exclude the setup process that
  still has the manager's privileges.
  When a slow system manager leaves launch unconfirmed at the observation
  deadline, check the same launcher and unit once more within a bounded
  interval. Never launch another copy. Recognize completed short runs even
  after unit collection. Reject an observed account mismatch and require
  a verifiable account for a running process. Finish both output streams
  before finalizing. A rejected launch cannot establish a passing result.
- **REQ-TEST-02** (revised 2026-12-23) One current test slot exists per Git
  worktree. Compare the source and configuration digests, test, targets,
  checks, cases, tier, proof and applicable origin. Check again under admission
  before launch. Check the actual working bytes, tracked link targets and
  owner execute bit even when Git status suppresses a change. Refreshing
  Git's file metadata alone must leave the source identity unchanged.
  Preserve a different active run unless explicitly replacing
  its exact `replace_run_id`. If ownership changes, refuse that replacement.
  Stop only the identified workload (whole cgroup, TERM then KILL), prove the
  cgroup empty and remove only its disposable test directory before launch.
  Return `superseded_run_id` only for an actual replacement. Concurrent
  independent checks share one schema-2 graph.
- **REQ-TEST-03** (P1, in scope): Repository commands run as the physical
  non-root caller (all four UIDs), never as root or the daemon identity.
- **REQ-TEST-04** (P1, in scope): Timeout (`RuntimeMaxSec`) and cancellation
  kill every process in the unit cgroup; cleanup is proven, not assumed.
- **REQ-TEST-05** (P1, in scope; revised 2026-09-02): Successful status
  responses contain no log text. Terminal responses contain only bounded
  structured diagnostics and stable log references; raw stdout, stderr, stack
  traces, and arbitrary error prose require an explicit bounded log request.
- **REQ-TEST-06** (P1, in scope; revised 2026-09-02): `summary.json` is
  atomically replaced and contains: schema version, run ID, named test, status
  (running | passed | failed | timed-out | cancelled | interrupted |
  superseded), start/finish/duration, exit code, complete per-stream byte and
  line counts, content hashes and log references, structured diagnostics,
  caller UID, and descriptive client. Retained-byte and truncation fields are
  not part of the current contract because governed logs are complete.
- **REQ-TEST-07** (P1, superseded 2026-09-02): The former 4 MiB per-stream
  storage cap is removed. REQ-TEST-19 and REQ-TEST-20 now bound storage by
  completed-history retention and bound model-facing retrieval separately.
- **REQ-TEST-08** (P1, in scope): On daemon restart, a complete atomic
  summary is imported as-is; unfinished test units are stopped and marked
  `interrupted`. Nothing is resurrected, migrated, or retried.
- **REQ-TEST-09** (P2, done): A test-scoped ephemeral PostgreSQL and test
  containers carry the exact test identity and are removed on completion,
  timeout, supersession, or the next start. Declared shared/permanent
  database dependencies are never stopped and their data never deleted by
  test cleanup. Default to bounded memory storage, including PostgreSQL 18.
  A shared disposable test database may instead use disk and may declare
  100 to 512 connections. Disk with a limit above 100 uses a 1 GiB shared
  memory limit for parallel queries. Retain the existing case template
  behavior, deployment settings and digest checks. Report measured capacity,
  observed peak use and grouped errors to the responsible test review.
  Keep missing measurements unknown and raw diagnostics private.
- **REQ-TEST-10** (2026-08-28, done): An extension-dependent test may use a
  reviewed PostgreSQL-compatible image pinned by immutable SHA-256 digest.
  The root daemon alone pulls and verifies the exact digest; generated
  credentials, loopback publication, disposable storage, attribution, and
  exact cleanup remain identical to the official-image fixture.
- **REQ-TEST-11** (2026-09-02, done; supersedes
  DC2-2026-09-01-INDEPENDENT-CHECKS-NO-BUDGET): A repository test declaration
  uses schema 2 and a finite acyclic graph. Schema 1, legacy single-command
  declarations, translation, and fallback are rejected. Every dependency-ready
  leaf enters DevCoordinator's host-wide adaptive admission queue immediately;
  `after` waits for terminal completion and `requires` additionally requires
  success. Repositories do not encode host capacity as fake dependencies or
  run a second worker-budget system.
  Allow independent checks to use their separate managed output directories
  concurrently, including equal logical names. Check repository path
  conflicts across all explicit outputs.
- **REQ-TEST-12** (2026-09-02, done; supersedes
  DC2-2026-09-01-DETERMINISTIC-CHECK-COMPLETION): Normal check progression comes only
  from the exact process exit or a dedicated inherited completion event bound
  to the run and check identity. Elapsed time is never success or readiness.
  A check or expanded case may declare `timeout_seconds` only as a failure
  ceiling; expiration records `timed_out`, terminates its complete process
  group, and never advances as success. The test-level systemd deadline remains
  the outer containment watchdog.
- **REQ-TEST-13** (2026-09-01, done): Live and terminal status includes a
  bounded, atomically replaced check report: proof kind, selection, exact
  state and monotonic duration per check, declared artifact receipts, and one
  ordered failure index. Ordinary failures do not stop independent checks or
  completion-only successors; success-dependent checks become explicitly not
  meaningful. Only an explicitly unsafe/stop failure cancels remaining work,
  and every path completes the existing cgroup/container cleanup contract.
  Failure blocking propagates through the full prerequisite closure regardless
  of declaration order. Every terminal outer run closes remaining live child
  states; rejected, missing, mismatched, and incomplete executor reports have
  bounded public reasons while raw contents remain private. Admission observations
  expose waiting, granted, executing, and finished leaf counts, actual grant and
  process timestamps, and separate accumulated queue and process durations. Checks
  waiting for capacity have no process start time. Console shows this distinction
  during the run; historical reports without observations remain readable.
- **REQ-TEST-14** (revised 2026-12-16) Explicit check selections and a
  retry of a failed, timed-out, or cancelled check are diagnostic only.
  When the outer unit ends before its executor seals its report, retain a
  failed-run retry receipt with reconciled child states while preserving the
  original report bytes. Existing terminal snapshots are reconciled on read;
  an explicit retry may recover a missing receipt from the exact matching,
  stopped current run's retained report. Missing or invalid reports never
  become invented successful evidence. Retry begins only after an original
  complete run finishes, includes the target's prerequisite closure, reuses
  only exact matching regular-file artifact receipts, reruns non-reusable
  setup, and rejects reuse after source, configuration or artifact changes.
  A valid original failed selection with stale evidence runs afresh with
  current prerequisites, `selected` proof and a separate origin reference.
  Preserve earlier receipts. Reject invalid origins or unresolvable selections
  before disturbing active work. Bounded evidence stores no source, commands, environment values,
  credentials, raw output, or caller identity. Only a fresh complete passing
  graph is release-quality proof (DC2-2026-09-01-DIAGNOSTIC-CHECK-EVIDENCE).
- **REQ-TEST-15** (2026-09-01, done): A normal DevCoordinator2 source restart
  requires the canonical checkout to be a clean `main` exactly matching the
  fetched `origin/main`, atomically closes test admission, waits on exact
  active-run receipt events until every current test and cleanup finishes, and
  only then restarts from that checkout. Abort restores admission and leaves
  the existing process running. A stale installer lease recovers. Explicit cancellation records a
  bounded operational reason; unexpected daemon restart retains REQ-TEST-08
  and never reconnects or resurrects work
  (DC2-2026-09-01-UPGRADE-TEST-DRAIN,
  DC2-2026-09-01-TRUSTED-LIVE-CHECKOUT).
  Report actual activity, the verified installer owner and operation, the
  affected release, deadline, measured prior switch time when available and
  a safe next action. Allow a bounded wait with admission open before the
  guarded drain. Postpone on drain timeout without cancelling another job
  or extending a deadline. Report installation conflicts and maintenance
  changes to the installation's Telegram agent for review. Preserve distinct
  refusals through a service restart. Only the agent decides whether to
  notify subscribers. Read-only inspection sends no notices.
- **REQ-TEST-16** (2026-12-18, done): Host-wide Auto capacity begins at
  twice the available logical CPU count and retains learned capacity on restart.
  When local checks wait behind the learned limit, two consecutive 15-second
  observations of spare CPU and safe memory allow more checks immediately.
  Grow by up to the number of idle logical CPUs, at least one when below 98%,
  at most doubling and never exceeding demand or the administrator maximum.
  After a ten-minute workload epoch, capacity can still increase 25% with
  saturation in at least half the samples and CPU and memory p95 below 90%.
  CPU pressure requires at least three continuous minutes at or above 98%.
  A gap in sampling or a lower reading breaks that interval. Short peaks do
  not count against future learning. Sustained pressure marks a ten-minute
  epoch for a 25% reduction. Memory
  uses `MemAvailable`. Sustained CPU pressure pauses new grants without killing
  active work until two samples put both measures below 95%. A host memory
  emergency (available memory at or below 10%) immediately pauses grants and
  invokes one asynchronous containment worker. It selects positively owned
  active tests by measured memory, largest first, and rechecks host memory
  after each exact-run stop and cleanup. Negligible test wrappers (remaining
  measured tests below 1% of host memory) are not blamed for unrelated service
  pressure. Emergency stops remain failed runs with `memory_pressure` reasons,
  retained logs and normal owned cleanup, never successful or operator-cancelled
  results. Two samples with memory use below 85% and CPU below 95% restore
  admission after a memory emergency. Missing evidence
  never proves recovery. An emergency also marks the current workload epoch
  for a 25% reduction, reported as `memory_emergency`, once the existing
  ten-minute minimum run duration is met; it cannot instead teach Auto to grow.
  Otherwise, missing evidence
  causes no adjustment. An administrator may set or clear one host-wide
  maximum; lowering it never kills active work. Learned/effective capacity,
  the cap, active/waiting counts, pause state, and append-only adjustment
  evidence are available through CLI, MCP, and Console.
- **REQ-TEST-17** (2026-09-02, done): Every schema-2 check declares its
  minimum validation tier: `development`, `pre-merge`, or `release`.
  Development runs development checks; pre-merge adds pre-merge checks; release
  runs all three. `test.start` defaults to release when the caller omits the
  tier. Selected checks and development/pre-merge runs are diagnostic; only a
  fresh complete passing release run is readiness evidence.
- **REQ-TEST-18** (2026-09-02, done): A check may be a preflight whose
  declared invalidation targets become real success dependencies. All safe
  independent preflights finish; a failed preflight prevents each target from
  launching and reports it as `invalidated`, while unrelated branches continue.
  One bounded discovery step may expand a reviewed command into at most 4,096
  cases from a 2 MiB inherited-descriptor JSON manifest. Cases may append only
  bounded IDs and arguments to that command, cannot replace cwd/environment or
  recursively expand, and each receives central admission, process ownership,
  deadline, logs, result, and cleanup.
- **REQ-TEST-19** (2026-09-02, done): The Rust execution plane drains and
  retains every byte of stdout and stderr for every governed check, discovery
  step, and expanded case, with no per-stream byte or line limit. Each leaf's
  streams live in its own stable run-relative folder and carry exact byte and
  line counts, first/last timestamps, and SHA-256 hashes. A storage write or
  sync failure makes the affected evidence unsafe rather than silently
  truncating it. Aggregate views may index or reference leaf streams but must
  not become a second lossy source of truth.
- **REQ-TEST-20** (2026-09-02, done): DevCoordinator tracks every governed
  log folder and regularly removes only inactive completed history that is
  older than either configured boundary: 24 hours or the newest three retained
  runs for the same repository/test/check/case identity by default. Both
  boundaries are administrator-configurable, persist across restart, and are
  visible through CLI, MCP, and Console. Cleanup is exact-target, path-contained,
  crash-safe, and never removes the active run or the newest protected history.
- **REQ-TEST-21** (2026-09-02, done): Normal completion exposes a bounded
  ordered diagnostic index containing failed check/case identity, exit status,
  timeout or cancellation category, structured source file and line when
  supplied, error category, structured expected and actual values, a stable
  duplicate-group fingerprint, and supporting log references. It contains no
  raw stdout/stderr, stack trace, or unclassified error prose. Rust ingests
  declared JUnit XML, Playwright JSON, Rust JSON records, and a bounded inherited
  DevCoordinator diagnostic-event channel; malformed or unavailable evidence
  is reported as a structured evidence condition rather than scraped from
  console text. Ranking is deterministic: explicit failure events, assertions,
  compiler diagnostics, panic/exception headers, first relevant stack frames,
  process termination, browser console/network failures, final non-empty lines;
  repeated entries collapse by fingerprint and count.
- **REQ-TEST-22** (2026-09-02, done): `test log catalog`, `tail`, `search`,
  `range`, and `failure-context` expose progressive log disclosure for one
  authorized run/check/case/stream. Catalogue results contain names, exact byte
  and line counts, time range, complete/truncation state, SHA-256, expiry, and
  structured-evidence availability without log content. Retrieval always has a
  strict response-byte ceiling and stable line/cursor coordinates: tail defaults
  to 50 lines; search is fixed-string by default with bounded matches and
  context; range reads an exact line or byte interval; failure-context applies
  the deterministic REQ-TEST-21 ranking. No command performs language-model
  summarization or returns an unbounded stream.
- **REQ-TEST-23** (2026-09-03, done): A formal Web UI check running under the
  governed executor receives one private run/leaf evidence directory and
  publishes `journey-evidence.json` there. A caller that keeps reports at
  explicit artifact paths retains those outputs and also publishes a unique,
  atomic, immutable bundle below `formal-runs/`; concurrent formal batches do
  not replace one another. The strict manifest orders every
  declared route/state/viewport cell, records only action kinds/outcomes and
  finding kinds, and binds its masked viewport/full-page PNGs by actual size,
  dimensions, and SHA-256. It contains no action values, selectors,
  credentials, entered values, placeholders, or absolute paths. The complete
  bundle is retained and pruned with that exact log leaf.
- **REQ-TEST-24** (2026-09-02, done): An authenticated Console administrator or
  trusted local caller can list one exact retained run's privacy-safe journey
  metadata and request one exact screenshot in bounded chunks. Every request
  is repository/worktree/run/check/leaf/image-bound, uses no-follow contained
  reads, validates PNG dimensions and the manifest SHA-256 before disclosure,
  returns no private filesystem path, and distinguishes absent/expired,
  unknown, and tampered evidence. The edge keeps no repository filesystem
  authority.
- **REQ-TEST-25** (2026-09-02, done): A Console annotation never modifies its
  evidence PNG. Creating one validates bounded normalized geometry and plain
  feedback text, atomically creates an ordinary repository `user_feedback`
  Plan task, and stores the screenshot anchor and discussion alongside that
  task. Replies, author edits, resolve/reopen, and explicit author deletion are
  persistent; resolving/reopening/dropping the annotation updates the linked
  Plan task, and the original task/event history is never erased.
- **REQ-TEST-26** (2026-09-03, amended 2026-09-05): A settled direct process check may
  declare up to eight required non-secret evidence directories, each with a
  caller-selected byte ceiling no greater than 2 GiB and no more than 4,096
  regular files; the combined declared ceiling is at most 2 GiB. The executor
  copies the trees without following links into that exact check leaf, records
  sorted per-file size/SHA-256 plus one domain-separated tree digest, and binds
  the manifest to run, test, check, source, configuration, proof kind, and
  requested tier. Empty, overlapping, reserved, changed, oversized, aliased,
  special-file, and fan-out declarations fail the check. Retention removes the
  copy atomically with its run. Trusted local callers and authenticated
  administrators can list a bounded manifest page and read one exact verified
  file chunk; the CLI can reconstruct selected trees only in a new caller-owned
  destination and revalidates every file and tree hash. No operation exposes a
  private source/storage path or writes a caller-selected server-side export.
  Ordinary failed checks retain diagnostics after confirmed cleanup without
  changing their verdict or supplying reusable build receipts; cancelled,
  timed-out, unsafe, and unstarted processes do not publish artifact snapshots.
  The run and check in a retained manifest identify the capture. A fixed
  source directory can contain evidence from another run. Explain this in
  command help and configuration guidance. When attribution matters, require
  a producer receipt matching the intended run and check. Preserve the verdict
  and older diagnostics regardless of whether that receipt qualifies.
- **REQ-TEST-27** (2026-09-03, done; amended 2026-09-03): Opening a retained
  test stream in the Console immediately renders its newest bounded text. The
  ordinary reading journey never asks for a paging control or line/byte
  coordinates: reaching the earlier-output boundary automatically follows one
  returned tail cursor and preserves the exact reading anchor; short pages
  auto-fill only until scrollable or exhausted. Search and failure results
  extend from their lower boundary, while return/refresh latest remains an
  explicit action. Numbers, timestamps, keys, strings, boolean/null values,
  and textual failure/warning/success terms receive deterministic highlighting;
  valid JSON and JSON-lines are pretty-printed with a textual format label.
  Every source token is escaped and remains untrusted text tied to its original
  line coordinates. Technical metadata stays available on request, stream
  switching loads automatically, paging failures preserve visible output with
  an exact retry, and a refreshed Tests row does not break dialog focus return.
  The Console continues to compose bounded REQ-TEST-22 operations and never
  requests or renders an unbounded stream.
- **REQ-TEST-28** (2026-12-16) A focused request validates document syntax,
  shared settings, selected tests, effective tiers, required dependencies,
  preflights and applicable cleanup. Report errors in independent draft
  definitions separately. Reject ambiguity or defects affecting execution.
  Retain strict full-configuration validation.
- **REQ-TEST-28a** (2026-12-19) Use the same 64-character grammar for test,
  check and evidence names through admission, collection and retrieval.
  Allocate empty run-specific evidence directories by default. When an
  existing tool needs a fixed directory, omit unchanged files and require
  fresh results for success. Save the original plan, terminal summary and
  report with the retained run. Verify its identities and evidence even if
  another test has since started. Let an authorized caller protect failed
  diagnostics against replacement or cleanup for up to 24 hours per request.
- **REQ-TEST-29** (2026-12-18) Within the same admission broker, let
  reviewed lightweight wrappers run remote work and collect completed
  results when local build slots are full. Reserve separate bounded local
  coordination capacity for execution and collection. Give a remote host
  one owner across both roles. Preserve named resource conflicts, fair
  turns, the administrator maximum, pressure pauses, ownership checks,
  drain, cancellation, cleanup, evidence and normal proof requirements.
  Bind approval to the actual registered non-root caller, checkout, source,
  configuration, selection, tier and command. Allow inspection before the
  first run without dispatch or a grant. Recheck at admission. A check name,
  client declaration or repository setting cannot grant an exception.
  Ordinary local work keeps its existing limits. Show the location, waiting
  reason, queue position and live wait separately from process time.
  Allow a separately reviewed transport to bind its exact executable,
  dependencies, inputs and destination without reapproving unrelated
  source edits. Coordinate its claim with that destination's own queue.
  Keep a complete source and configuration identity for test evidence.
  For verified returns keep the original exclusive ticket from authenticated
  handoff through a single launch, durable result acknowledgement and verified
  workspace removal. Preserve the hold through connection and worker restarts.
  Lost replies must never permit a second launch or premature release.
- **REQ-TEST-30** (2026-12-19) Keep controller admission and finalization
  separate from executor start and finish. When verifying retained runs for
  relocation or cleanup, require matching identities and an ordered execution
  interval inside the recorded controller interval. Check times must agree
  with that execution. A reviewed interrupted run may retain an unfinished
  report only under its existing specific exception. Reject ambiguous records
  before using one run as evidence for recovery, replacement or removal.
  Preserve independent ownership, live use, retention and loss checks.

## Direct execution (REQ-EXECUTION)

- **REQ-EXECUTION-OUTPUTS** (2026-12-19) A submitter can require exact
  regular files separately from recursive outputs and request review before
  cleanup. Check worker support at submission and on connection. Keep existing
  submissions, keys and recursive semantics. Never silently widen a request.
  The receiving controller independently checks the downloaded bundle and
  retains the workspace on missing, unsafe or ambiguous evidence. Keep review
  and recovery holds through restarts until the submitting account authorizes
  release of that job and digest. Require a verified durable local copy at
  acknowledgement, including after a lost file or interrupted transfer.

## Repository messages (REQ-MESSAGE)

- **REQ-MESSAGE-01** (2026-12-18) Let an authorized agent reach every pending
  repository message, including a review reminder beyond the first full page.
  Order by creation instant and a unique stable ID. Acknowledge or resolve a
  page marker without losing its position. Reject foreign and unknown markers.
  Report another page only if another matching message exists.
- **REQ-MESSAGE-02** (2026-12-18) Show current claims and allow reclaim at
  expiry. Acknowledgement requires the live claimant. Hide resolved reminders
  from polling, claims, acknowledgements and inline delivery. Preserve review
  history and require a validated review receipt for completion.
- **REQ-MESSAGE-03** (2026-12-22) Register a native reminder recipient on
  creation of its own workstream. Renew only the same active registration.
  Inspection, lease expiry and following a clock never transfer ownership.
  Restore message delivery on expiry, suppress duplicates on renewal and keep
  inline reminders with their recipient. Explicit registration transfers
  pending reminders while preserving dates, escalation and review receipts.
- **REQ-MESSAGE-04** (2026-12-22) Provide local private Agent Hub registration
  through the authenticated socket with bounded private input and response.
  Publish credentials only to a new 0600 profile in an owner-only directory
  outside Git. Reject links and races. Limit output to fixed status values
  and treat any uncertain registration as requiring reconciliation before
  another attempt. Preserve the existing registration and membership checks.

## Agent Settings and assignments (REQ-ROUTING)

- **REQ-ROUTING-01** (2026-12-18) Wake bounded background discovery when
  settings or instructions need a supported catalog. Coalesce requests, keep
  reads responsive and preserve stale data on failure. Show availability once
  per harness. Never invent a pair or expose provider credentials.
- **REQ-ROUTING-02** (2026-12-18) Show one profile per verified source and
  harness. Use registered membership or verified local clone provenance.
  Preserve independent exceptions, ambiguous sources and unrelated profiles.
  Follow every page. Settings and effective assignments must agree. Check the
  intended profile and revision again before saving. Keep rule history.
- **REQ-ROUTING-03** (2026-12-18) Keep the role editor usable across viewport
  sizes and keyboard navigation. Preserve edits during discovery. Require
  supported pairs for new targets. Reset previews the inherited result until
  saved. Preserve unchanged inherited rules and omit retired roles from current
  instructions.
- **REQ-ROUTING-04** (2026-12-18) Show the new Telegram provider before
  saving a switch to Codex, Claude or Antigravity in global settings. Guard
  that switch with the observed runtime revision. Choosing a harness without
  saving, editing a repository, or saving Cursor or Other leaves the provider
  unchanged.

- **REQ-ROUTING-05** (2026-12-19) Give the installation's Telegram agent a
  persistent working directory for its knowledge and user preferences. Deliver
  incoming messages and diagnostics when idle. Let the active agent read and
  acknowledge them during a turn, skipping later delivery of the exact versions
  acknowledged. Supply conversation context and actual forwarding receipts.
  Let the agent interpret the user's words and decide when and where to reply.

- **REQ-ROUTING-06** (2026-12-22) Let a trusted local agent send an authorized
  private file through the installation bot to a linked administrator. Support
  ordinary images, audio, video, animations, voice and video messages,
  stickers and arbitrary documents without a project profile or public URL.
  Bind each upload to its exact destination and sender. Verify its contents,
  recheck access on delivery and preserve a separate receipt across restart.
  Distinguish Telegram acceptance with a message ID from pending, rejected
  and uncertain delivery. Prevent accidental repeats. Keep ordinary text,
  private reply routing and automatic three-option design albums available.

## Private project delivery (REQ-LOCAL-PROJECT)

- **REQ-LOCAL-PROJECT-01** (2026-12-18) Let the registered owner verify an
  authorized in-place save of a private project. Require
  a real trusted product to open and cold reopen one changed generation.
  Recheck the exact user, checkout, release, client, project identity,
  inventory and complete release proof at delivery. Retain bounded evidence
  without private data or paths. Reject stale, linked, substituted or
  unobserved inputs. Preserve the rules for other delivery kinds and record
  that access stays on the owner's host with the local client.
- **REQ-LOCAL-PROJECT-02** (2026-12-19) Keep the complete directory proof.
  Let the owner separately verify a versioned design on a
  local branch. Verify the complete committed tree, index and working files
  against one another. Require a real change to the design, then the same
  saved source, branch, registration and client on both opens and at delivery.
  Only exact, explicitly named transient files may vary. Bind all other
  working files, including untracked or ignored inputs, to the saved result.
  Keep Git internals, private paths and product data out of evidence.
- **REQ-LOCAL-PROJECT-03** (2026-12-19) Treat project files as opaque
  inputs in both profiles. Accept hidden entries, source, binaries, arbitrary
  filename bytes and executable files. Launch only the owner's trusted
  client. Preserve containment and never execute a file based on its name,
  permissions or contents.

- **REQ-LOCAL-PROJECT-04** (2026-12-19) Offer an owner-side preflight,
  adjustable measurement and time budgets, and safe explanations by phase.
  Read ordinary packed repositories and signed commits without invoking Git
  hooks. For linked designs bind the pinned product, committed source, saved
  working files and explicitly authorized child directories independently.
  Never infer access to another directory from the contents of a project.

## Project inventory (REQ-PROJECT)

- **REQ-PROJECT-01** (2026-12-18) Publish the branch and worktree inventory
  of every authorized physical repository before inspecting individual
  checkouts. Preserve prior successful observations when an inspection fails.
  Keep incomplete copies protected. A changed branch or commit invalidates
  the clean result. Indexed storage lookup must validate the full owner and
  path, include nested local outputs and explicit associations, and reject
  stale bindings. A prefix match alone grants no authority.
- **REQ-PROJECT-02** (2026-12-18) Persist bounded progress across restarts
  and share it with equivalent requests. Yield between projects. Retry a
  timed-out checkout status once in a fresh turn, then continue independent
  observations. Advance project freshness only on complete success. Active
  requests must never instruct a caller to resubmit them. A partial result
  identifies the failed stage and how to recover.
- **REQ-PROJECT-03** (2026-12-18) Show newly published heads during a
  continuing refresh and reload successful results even when a sibling
  fails. Keep the selection, search, unsaved edits and pending indicator.
  A partial result remains visibly incomplete. The existing Retry control
  requests a new observation after a terminal refresh failure.
- **REQ-PROJECT-04** (2026-12-18) Treat installer-owned edge sources as
  protected deployment copies. Never register or remove them as developer
  worktrees. Check ownership and exact detached Git metadata, preserve
  historical copies and distinguish them from current ones. Report incomplete
  observations when the evidence conflicts. Keep one copy of each hold.
  For a repaired rollback pointer, require the matching locked Git record
  and both names of the exact private recovery file. Preserve every hold.
  A linked fetch may leave clean main at the installed revision behind a
  proven descendant. Allow inspection and repair of the verified running
  gateway in that state. Verify its script, Console tree and access rules
  before advancing main. Preserve restart and candidate identity checks.
- **REQ-PROJECT-05** (2026-12-19) Show registered local copies even when
  their source has more than 4,096 branches. Page the complete reference
  listing within 8 MiB per clone and the worktree listing within 1 MiB.
  Give GitHub names and heads their own 8 MiB budget. Report failures per
  source. Verify large inventories across visits on the original job. Publish
  each source atomically, retaining IDs, intent, holds and last verified data
  on failure. Bind paging cursors to the published revision. Only a complete
  listing can establish absence in that clone or on its remote.
  If a local Git listing times out, recheck the same source once in a
  later turn of that job. Preserve the last complete observation and any
  pending comparison across restarts. A second timeout leaves that source
  incomplete. Keep other sources moving.
- **REQ-PROJECT-06** (2026-12-19) During a bind retarget or a move preserving
  terminal runtime IPC, a temporary mount of an ancestor may disappear during
  inspection. After checking all namespaces, verify the same directory and
  mount binding and perform a fresh inspection. If only ancestor mounts
  remain, allow up to 500 ms for a kernel notification. After a change or
  timeout, verify the binding around one final inspection of all namespaces.
  Only a complete, clear inspection can allow the move. A notification or
  timeout alone never proves that an alias disappeared.
  Direct or nested aliases, changed bindings, persistent exposure, incomplete
  evidence and active use still block the move. Keep the original deadline.
  For later moves and returns, verify the unbroken sequence of committed
  directory identities, original plan bytes, exact run and terminal evidence.
  Refuse incomplete or ambiguous history and preserve every earlier receipt.
- **REQ-PROJECT-07** (2026-12-22) Account for explicitly registered linked
  working copies of bare Git stores. Recheck their physical identities,
  lookup paths and Git return pointers at refresh. Count shared storage once.
  Leave unverified totals unknown. Observation grants no execution or removal
  authority and creates no primary checkout.
- **REQ-PROJECT-08** (2026-12-22) If a process loses its mount namespace
  during copy or mount inspection, allow a bounded recheck of the same
  process within the original deadline. A confirmed exit permits inspection
  to continue. A timeout or an exit in progress cannot establish that the
  process has finished. Keep live processes, ambiguous identities, unreadable
  evidence, active file handles and mount aliases protected. Retain the
  original verification and recovery requirements.
  During cleanup, relocation and terminal runtime inspection, account for
  worker threads that outlive their main thread. An empty list of handles
  on the exited main thread cannot prove that the workers released the files.
  Continue independent checks while shutdown is in progress. Resolve all
  pending exits within one bounded wait for the inspection. Verify every
  affected identity before allowing the operation to proceed. Preserve the
  original deadline across repeated checks.

## Managed cleanup (REQ-CLEANUP)

- **REQ-CLEANUP-01** (2026-12-16) Prefer targeted revalidation of eligible
  storage and checkout selections. Give expiring requests a turn. A delay
  or unrelated edit may trigger a new safe plan only after checking the
  original authorization, identity, exact contents, ownership, activity,
  dependencies, recoverability and protections. Preserve deadlines and
  prior receipts. Never refresh or transfer consent for loss. Hold unknown,
  active and protected resources, credentials, data and required evidence.
  Require independent proof for tracked content hidden from Git status.
  Preserve files with unverified changes through initial and renewed review
  unless the user has given applicable, current consent for that exact loss.
  Recheck the relevant checkout facts when recording a removal intent.
  If a revision or a deadline changes during inspection, allow a bounded
  fresh review of an unstarted, proven-safe group on the same local job.
  Keep the original plan, earlier receipts and any pending effects intact.
- **REQ-CLEANUP-02** (2026-12-16) Complete independent safe parts of a local
  cleanup request. Report item receipts and specific reasons for every hold.
  Keep dependent groups and explicitly atomic reviews together. Ordinary
  authorized edits and file removal remain direct source operations.
  Give checkout removal start, status and cancellation replies a bounded
  100-second window for fresh verification. Keep ordinary status deadlines,
  request admission and access controls unchanged. If a reply is lost,
  help the caller identify and inspect the same job. A missing reply cannot
  certify removal or authorize another start or cancellation. Read the
  complete current Git worktree list once for each affected store per
  status request. Keep separate checks of each target's identity, removal
  receipt and path. Recheck the relevant Git registration and path before
  accepting a removal as proof for branch retirement. A recreated directory
  or registration invalidates that target's proof.
  When a final Git check refuses a checkout before the first unlink, report
  the item as blocked with the specific reason and no space change. Preserve
  earlier receipts and distinguish a refused item from an attempted removal
  that may have left partial changes.
  For a loss-free, non-atomic local batch of linked checkouts with the same
  caller, allow verified forward changes to existing branches of retained
  worktrees and their corresponding Git refs during review and removal.
  Verify full membership, symbolic destinations, selected contents, status,
  locks, private history and recovery. Preserve the exact comparison for
  legacy proofs, independent clones, explicit atomic groups and requests
  with possible loss. Never count a selected sibling as a recovery source.
  When a concurrent fetch makes a missing integration commit available,
  repeat the complete Git observation once. Require the original proof of
  integration and ancestry. Do not fetch or update refs for cleanup.
- **REQ-CLEANUP-03** (2026-12-17) A trusted local operator can finish a
  previously interrupted keep-data retirement of a stopped private process
  after verifying its handover. For a detached runtime with a single
  declared private file, check the exact file and all checkout identities,
  owners, generations, process activity and saved declarations. Leave the
  file in place, keep its checkout protected after retirement and retain
  independent protection records across retries, rescans and deployment ID
  reuse. Preserve active successors, release evidence and rollback data.
- **REQ-CLEANUP-04** (2026-12-17) Resume an interrupted inventory in the
  original job. Visit unobserved repositories and linked working copies
  before revisiting completed ones, then prefer older observations. Reuse
  only complete observations after bounded checks of ownership, Git and
  directory identities, tracked paths, generated data and relevant use.
  Keep the original timestamps. Recheck changed, expired or uncertain
  sources and report gaps when coverage cannot be confirmed. Finish the
  job before reclaiming its private checkpoints. Resuming inventory grants
  no authority to remove data and never extends a plan or consent.
  No recovery authorizes deletion of persistent data or unrelated files.
- **REQ-CLEANUP-05** (2026-12-17) Explain a known hold when reading a
  terminal checkout review or cleanup job. Use the original request, plan
  and item receipts to distinguish checkout removal from storage cleanup.
  Leave the result readable without inferred instructions when the evidence
  is incomplete or contradictory. Offer only an inspection or new review
  for the unresolved work. Preserve every prior result and deadline.
  A new review never renews approval for loss.
- **REQ-CLEANUP-06** (2026-12-17) Keep cleanup history readable after an
  artifact leaves the inventory. Return each matching job once with its
  original receipts. A caller following the returned cursor must be able to
  read every retained job even when several share a creation millisecond.
  Bound database waits for the entire page so the normal client can receive
  a useful diagnostic. When a transient read fails, suggest retrying that
  page with the same filter. Never repeat a cleanup to recover its receipt.
- **REQ-CLEANUP-07** (2026-12-17) Stop admitting new removal steps when
  shutdown is observed. Finish a step that already recorded its intent and
  save its result. Leave unfinished cleanup resumable under the original job.
  On restart reconcile unresolved intents first, retain completed receipts
  and respect cancellation, dependency groups, atomic review and approval
  deadlines. Never use a restart to extend permission to discard data.
- **REQ-CLEANUP-08** (2026-12-18) Allow an authorized caller to protect
  an artifact while a worker is only checking it. Preserve all unexpired
  coverage during that check. Reject a conflicting change as a whole and
  name the exact job to wait for when its identity and active claim can be
  confirmed. Otherwise direct the caller to inspect the artifact. Never
  overwrite a concurrent pin, accept an observation that missed a new
  lease or remove a protected alias, parent or child path. Start a grant
  after row waits and never report a known expired grant as active.
- **REQ-CLEANUP-09** (2026-12-18) Let scans and targeted revalidation
  advance under sustained demand for test capacity. Share a bounded turn
  among ready observations. Keep each job's identity, maintenance limits,
  pacing, priority, cancellation and durable state. Allow waiting tests
  to advance and yield to urgent cleanup and overdue checkout reviews.
  Honor current capacity, pressure, pauses and shutdown. Progress never
  establishes freshness or permission to remove anything. Scope probes to
  the affected resources and show the actual cause and duration of waits.
- **REQ-CLEANUP-10** (2026-12-18) Verify the owner of configured generated
  output in primary and linked checkouts. Match current registration and
  native Git identity at discovery, revalidation and removal. Preserve source
  tracked in any enclosing checkout, including staged files and staged
  deletions. Hold ambiguous or changed owners and legacy plans without proof.
  Allow a new full check of the same eligible registered artifact. Preserve
  active use, recoverability, data, evidence and all prior deadlines.

- **REQ-CLEANUP-11** (2026-12-18) Bound disposal registration within the
  ordinary transport window, including queue time, native inspection and
  database contention. Recheck the exact observation and disposal authority
  before commit. Roll back on failed or overdue checks. Let identical requests
  read the same current decision once, without another write. After an
  uncertain reply, direct callers to inspect the artifact before proceeding.

- **REQ-CLEANUP-12** (2026-12-19) Let a single recoverable, clean, registered
  linked checkout pass removal review while unrelated worktrees advance.
  Verify the target's identity, owner, ancestors, contents, Git registration
  and retention proof again at removal. Keep membership checks for batches
  and refuse ambiguous or unsafe observations.
- **REQ-CLEANUP-13** (2026-12-22) Show the build outputs that leave with a
  checkout, those separately eligible for removal and those retained.
  Recheck exclusive ownership, activity, permissions and contents before
  releasing each allocation. Keep shared or uncertain outputs and preserve
  partial results. Report freed space only for verified removal receipts.
- **REQ-CLEANUP-14** (2026-12-22) Let trusted local callers demonstrate
  independent preservation of a linked checkout's complete ignored set.
  Bind a private recovery copy in registered build storage to that target.
  Verify bytes, ownership, permissions, attributes, links and contents again
  before removal. Preserve the recovery copy and reject changed, incomplete,
  active, ambiguous or protected inputs. Keep all other loss checks.
- **REQ-CLEANUP-15** (2026-12-22) Verify temporary test directories against
  their actual producer and an independent review for the exact run and
  checkout. A directory name, a line of text in a fixture or the project
  identity cannot establish ownership. Never run project code to inspect a
  fixture. Keep protected files, active runs, younger data, ambiguous inputs
  and changed trees in place. Recheck the proof after staging and preserve
  the original consent and recovery path.
- **REQ-CLEANUP-16** (2026-12-22) Apply the same proof to equivalent public
  resources in unrelated projects. Verify reviewed bundles in full against
  the published Git objects, index and working files. Recheck their contents
  during checkout removal. A folder name, a tracked file or a declaration
  inside the checkout cannot exempt credentials or private messages from
  protection. Keep generic storage cleanup and ignored-file review separate.
- **REQ-CLEANUP-17** (2026-12-23) Keep a checkout review on the same job
  when a temporary conflict interrupts the final Git check, verification
  of a recovery copy or saving progress. Count each target once. Recheck
  incomplete observations and hold any target whose safety cannot be
  established. Keep the requested grouping, protections and deadlines.
  A retry cannot grant or extend approval for loss.

## Event notifications (REQ-EVENT)

- **REQ-EVENT-01** (2026-09-04, done) The CLI and MCP expose the same
  protocol 3 operation, `event.wait`. One request contains 1..32 filters for
  test, deployment, planning, health, feedback, or other owned changes, one
  monotonic cursor, and a 1..100 result limit. Every filter has a unique safe
  identifier plus optional exact kinds, repository/deployment scopes, and RFC
  3339 deadline.
- **REQ-EVENT-02** (2026-09-04, done) One durable PostgreSQL journal
  allocates increasing global cursors and retains exactly the newest 1,024
  bounded typed events. Duplicate source identities reuse their cursor;
  occurrence timestamps never reorder delivery. A cursor below the retained
  floor or above the head returns `cursor_stale`; bounded floor/head evidence
  is disclosed only to trusted local or administrator callers.
- **REQ-EVENT-03** (2026-09-04, done): One scheduler owns every subscription
  and nearest deadline. It never creates a timer or polling loop per filter or
  client. A wake returns every due unsatisfied filter for that client together;
  a matching event suppresses that filter's heartbeat while unrelated due
  filters remain in the same response.
- **REQ-EVENT-04** (2026-09-04, done): Cursor capture and scheduler registration
  have no publication gap; a supplied cursor replays an event that arrived
  before the wait. CLI and MCP keep the request connection open, and socket,
  HTTP, or MCP cancellation drops the subscription. At most 256 waits and a
  bounded command queue are admitted; excess demand returns `busy`.
- **REQ-EVENT-05** (2026-09-04, done): Every scheduler wake reauthorizes the
  physical local caller or verified edge identity against current grants.
  Public callers receive only
  repository/deployment events visible through current grants; feedback and
  server-only events remain administrator-only. Payloads are category-specific,
  at most 8 KiB, and contain no raw output, credentials, e-mail addresses,
  private paths, or arbitrary source fields.
- **REQ-EVENT-06** (2026-09-04, done): Native test lifecycle, deployment,
  planning, feedback, repository, access, bug, and daemon-start boundaries
  publish directly. The existing centralized health sampler/alert observer is
  the sole polling boundary for owned health sources without native events.
  Restart ends current waits but retained cursors replay after reconnect. The
  Coordinator models only events and elapsed filter deadlines—not agents,
  task execution, conversations, turns, wake-ups, or server-initiated action.

## Deployments (REQ-DEPLOY, P3)

- **REQ-DEPLOY-01** (P3, done): One permanent deployment containing HTTP, worker,
  Docker, and PostgreSQL components can apply, start, stop, restart,
  update, and roll back (current + immediately previous generation only).
- **REQ-DEPLOY-02** (P3, done): Concurrent mutation of the same deployment returns
  `busy`; it is never queued.
- **REQ-DEPLOY-03** (P3, done): Partial failure yields an honest `degraded` state
  listing exact running and failed components; no fake success.
  Reapplying may recreate an exact failed or inactive process unit only after
  proving its cgroup empty. Validate the request before runtime or log changes;
  preserve prior failure logs and refuse live, transitional or unknown units.
- **REQ-DEPLOY-04** (P3, done): Stop/restart/redeploy never deletes persistent
  database or volume data; destructive removal is a separate explicit
  action.
- **REQ-DEPLOY-05** (P3, in scope): Port and domain assignments are transactionally
  unique and every routed repository/worker component keeps one immutable stable
  lease across deployment generations. Route publication includes the lease
  identity and refuses mismatched, unleased, or unhealthy targets via atomic
  route-document publication. Non-routed blue/green components may remain
  generation-scoped.
  Report the failed route guard when available. Distinguish a withdrawn
  route from a failed apply. Keep genuine failed updates visible. Offer a
  component start on the selected Compose generation only with current
  proof of source, runtime ownership, health, listener, lease and independent
  control. Keep route publication and all start checks authoritative.
  Repeated process reconciliation must retain the rejected binding and
  original lease checks even after public route fields are cleared.
- **REQ-DEPLOY-06** (P8, done; amended 2026-08-24): A reviewed migration may
  import exact currently running native identities as a replaceable
  observed-only projection. It exposes attribution, status, health, and
  verified routes; stopped, missing, temporary, validation, test, conflicting,
  and historical records are excluded. Per DC2-2026-08-24-OBSERVED-LIFECYCLE,
  start/stop/restart and bounded logs act on the exact recorded containers;
  configuration authority (apply, rollback, remove, recreation) still requires
  adoption through repository configuration.
- **REQ-DEPLOY-07** (2026-08-24, done): An administrator can set, change, or
  clear the routed domain of any deployment from the Console (pop-up on the
  list and detail pages), CLI, and MCP (`deployment.set_domain`). For managed
  deployments the override survives re-apply until cleared; for observed
  deployments it lives in the observed projection and is replaced by the next
  current-state re-import. Domain uniqueness is enforced across managed and
  observed routes; the change is atomic. A deployment with exactly one
  port-leasing process/docker component routes implicitly without
  `route = true` (DC2-2026-08-24-IMPLICIT-ROUTE); deployment listings and
  status name their repository so instances are always attributable.
- **REQ-DEPLOY-08** (2026-08-28, done): A native Compose component may use a
  reviewed file set, an instance-authorized ignored interpolation file, and
  explicit finite services. A changed apply reruns finite services and
  requires exit 0 with a bounded generation receipt; unchanged convergence
  and ordinary start never rerun them. Every declared long-running service
  must remain running/healthy.
- **REQ-DEPLOY-09** (2026-08-28, done): A Compose declaration may explicitly
  permit exact start/stop/restart of selected long-running services. Finite
  and undeclared services are refused; unrelated services, completion
  receipts, volumes, and routes remain untouched. Live service and aggregate
  state distinguish an intentional stop from failure, and CLI, MCP, and
  Console expose the same reviewed controls.
- **REQ-DEPLOY-10** (2026-09-03, done; amended 2026-09-04): Every repository
  section on the Deployments dashboard starts expanded and can hide its entire
  dashboard independently. Inside an expanded repository, one **Workers**
  disclosure shows the factual worker count and hides or restores every worker
  row together; individual workers have no expanders and always show their
  complete facts and lifecycle actions when the group is open. Repository and
  Workers choices survive same-session Console rerenders, remain independent,
  use keyboard-operable controls with truthful `aria-expanded`/`aria-controls`,
  and make no API call merely to change density. Repository Tests additionally
  show the selected real run's tier, elapsed time, output size, recency, and
  proof type; Health shows current CPU, memory, storage, and deployment count.
  If the fast Usage collection reports only an uninitialized mapping, that
  repository's card resolves through the existing authorized detail read and
  updates in place; real missing, failed, or restricted states remain explicit,
  and no fact borrows another repository's data.

- **REQ-DEPLOY-11** (2026-09-07): Before runtime changes, preflight identifies
  every missing exact environment-file authorization without changing it.
  Existing administrators can update/reload the preconfigured policy without
  restart, preserve other entries and private ownership/mode, detect stale
  revisions, retain last-good state after invalid input, and inspect value-free
  durable receipts. Other instance settings remain restart-required.
- **REQ-DEPLOY-12** (2026-09-07): Running stored components alone cannot prove
  application readiness. Missing declared components yield degraded status;
  explicit source freshness includes successive dirty edits. New source and
  migrations require apply; restart preserves finite-service execution receipts.
- **REQ-DEPLOY-13** (2026-12-22) After a daemon or host restart, automatically
  restore assigned sites with running intent. Start their saved dependencies
  in order, verify the original owner, listener, application health and port
  lease before serving the route, and preserve the audience and generation.
  Retry delayed services with bounded backoff. Preserve data, credentials,
  finite receipts and independent stops. Never recreate missing inputs,
  revive expired previews or hide failed updates. Recover an unexpectedly
  stopped database even when its web process still accepts connections.
  Allow a complete application health request within the recovery budget.
  Require two consecutive PostgreSQL readiness checks on the same saved
  instance and retry incomplete checks even after the container starts.

## Accountability and health (REQ-HEALTH, P3/P4)


- **REQ-HEALTH-01** (P3/P4, done): Every managed process/container reports repository,
  deployment/test, component, physical caller UID, and descriptive creating
  client via daemon-owned labels/records that callers cannot override.
- **REQ-HEALTH-02** (P3, done): Every unlabeled Docker container appears as
  `unmanaged/unknown` within one observation interval; ownership is never
  inferred from names, ports, image tags, or paths.
- **REQ-HEALTH-03** (P4, done): Repository CPU/memory/storage aggregates reconcile:
  managed repositories + DevCoordinator + shared/unattributed = host total,
  without double-counting or invented per-database CPU/memory.
- **REQ-HEALTH-04** (P4, done): Metrics: 15 s CPU/memory sampling, 1-minute persisted
  aggregates, 5-minute storage sampling, 30-day retention, direct deletion
  of expired rows.
- **REQ-HEALTH-05** (P3, done): Automatic cleanup is limited to exact DevCoordinator-
  owned ephemeral work; unmanaged containers and persistent volumes are
  surfaced for explicit decisions; Docker prune is never a lifecycle
  operation.
- **REQ-HEALTH-06** (2026-08-24, done): The health surface answers "what exactly
  is unhealthy": every unhealthy deployment carries component-level reasons
  (state plus recorded error/healthcheck detail) and the Console offers the
  matching lifecycle actions next to them. Host CPU, memory, and storage
  expose 24h/7d/30d history (`health.history` with server-side downsampling
  via `points`; host storage is persisted every storage tick).
- **REQ-HEALTH-07** (2026-08-29): The Console exposes combined, content-free
  Codex usage by registered repository for fixed 24h/7d/30d windows. Every
  explicitly configured same-owner collector is read in place and contributes
  only measured facts; missing, unmapped, or unsupported collectors produce
  a visible warning that some usage may be missing. The Console calls these
  inputs configured Codex environments. The visible status stays concise; an
  adjacent keyboard-accessible information hint explains that each environment
  is a separate local Codex setup with its own usage history and that environments
  which supplied no data and unmeasured values are excluded rather than counted
  as zero. The Console never exposes internal collector terminology. Administrators see every repository and operators
  see only repositories where they hold operator-or-higher deployment access;
  viewers and individual collector identities remain excluded.
- **REQ-HEALTH-08** (revised 2026-12-17): `usage.repositories` shows every
  authorized row in under one second. A cold read continues to actual
  measurements or a specific gap for every row. Each collection uses one
  published view per capable source and indexed compact facts. Do not copy
  usage records or persist aggregates. Missing identities and unmeasured
  rows are neutral, partial measurements are amber, complete measurements
  are green and real read failures are red. A malformed identity is a read
  failure. Verify cold, overlapping, warm and repeated requests through
  settlement, including lists larger than the source cache.

- **REQ-HEALTH-09** (2026-09-04): Collector-backed usage collection, detail,
  and Progress token displays use disposable daemon-memory snapshots. Cold
  and stale reads return immediately and initiate one background refresh per
  exact repository/window. Save only display-ready projections, never source
  database copies; bound the cache to 128 entries and reuse snapshots for 30
  seconds after a refresh completes. For a list this period starts when the
  last requested row finishes. Preserve the cutoff while a collection is in
  progress. Check identities before opening the source view. If the producer
  confirms a pinned view has expired, allow one new view for that collection
  and recheck all its rows. Stop using a repeatedly expired view. Preserve
  genuine parameter errors on the affected request. Never mix publication
  generations in a completed list. Count saved and staged rows against the
  same memory limits. A failed refresh retains prior measured
  values with explicit saved-time/failure status, while an empty cache shows
  loading or unavailable rather than zero. Bounded completion waits update
  active pages without polling or overwriting a different route/range.
  Restart discards snapshots. Collector authority, bounded query deadlines,
  and operator/admin access remain unchanged. Collector indexing is a separate
  dependency; cache delivery does not prove an unreadable source is fixed.

- **REQ-HEALTH-10** (2026-09-04): Resolve repository identity without computing
  a usage summary when the configured collector supports identity-only lookup.
  Preserve a bounded legacy fallback and distinguish missing repository history
  from failed reads. Select repository-attributed operation IDs before loading
  detail records; use the collector-owned repository/operation lookup index
  without writing to its database. Verify real provider totals on both the
  reported repository Usage page and Progress, across supported time ranges;
  a responsive loading or error state alone does not satisfy this requirement.
  An owned source read may continue for up to five minutes. Foreground
  source waits remain bounded at 650 milliseconds. A page may continue
  the same read without restarting its deadline. A publication backlog
  alone must not hold an otherwise complete display request open. Verify
  that an unrelated list cannot starve repository details, or vice versa.

## Repository progress and forecasting (REQ-PROGRESS)

- **REQ-PROGRESS-01** (2026-08-30, done): An operator or administrator can
  choose a repository and view aligned hourly, daily, or Monday-aligned weekly
  buckets for terminal task completions, current planned task lines completed,
  terminal test outcomes, and provider-reported total tokens. Missing test or
  token evidence remains visibly missing and is never converted to zero.
  Discrete completions render as bars and their running total as a separate
  thin line with an explicit legend; no filled area implies another measure.
  The line paints behind bars and haloed value labels so it cannot hide a
  daily number at an intersection. Each lane reserves a protected label area
  before the plotted buckets; a first-bucket maximum and its compact value
  label cannot intersect the lane title or supporting label.
  The selected period's test pass rate divides all passing runs by all
  recorded runs. A point shows its own pass rate and the two counts with
  distinct labels. The period token total includes measured buckets only.
  Preserve the selected series and UTC interval across language changes and
  background refreshes when the corresponding point still exists.
- **REQ-PROGRESS-02** (2026-08-30, done): Terminal test summaries are copied
  into a symlink-safe, repository-local metadata history bounded to the latest
  1,000 runs. It contains no output, caller identity, private path, or command;
  malformed history makes test coverage partial/unavailable without changing
  the authoritative current test result.
- **REQ-PROGRESS-03** (2026-08-30, done): The next open release receives a
  deterministic likely-date range and confidence only when completion pace is
  measurable. The result exposes remaining sized and unsized work, recent
  velocity, test stability, scope movement, assumptions, and the absence of a
  target date. No release or insufficient pace produces an honest unavailable
  state instead of a guessed date. Translated date, confidence, remaining
  work and quality labels must remain readable and separate at all supported
  widths.
- **REQ-PROGRESS-04** (2026-08-31, done): Open work for the next release follows
  the same depth-first sibling order as the Plan and uses the owner-facing task
  title, recorded status, estimate, elaboration request, and a simple reopened
  state. Raw outcome, impact, unblock, verification, technical, and event-note
  prose does not render in this compact surface. Progress does not present a
  heuristic as owner priority and does not infer dependency, release-impact
  days, or a what-if ordering effect until those inputs are explicitly modeled
  and recorded.
- **REQ-PROGRESS-05** (2026-08-31, done): One responsive Progress destination
  implements the owner-selected factual release-work design. Repository,
  period, task selection, exact-value, project-menu, and exact Plan-continuation
  controls all work through the rendered UI; task selection is a local DOM
  update without another API read or page replacement. The named collection
  and selected repository remain primary across loading, empty, partial,
  denied, error, populated, long-content, desktop, 799 px, and narrow states.
  Progress identifies a verified publication delay separately from active
  loading. Its compact token response exposes no collector details. When
  exactly one configured and available source provides a valid measurement
  cutoff, the status names it. A cache write time cannot serve as that cutoff.

## Console navigation (REQ-CONSOLE)

- **REQ-CONSOLE-01** (2026-08-30, amended 2026-12-02, done): The global Console
  header remains one row at every supported width. Host destinations remain
  ordinary links and move into the accessible Console menu at compact widths,
  with truthful expanded state, keyboard dismissal, and focus restoration.
- **REQ-CONSOLE-02** (2026-08-30, amended 2026-12-13, done): Projects is the
  single project chooser. The Console root shows Health beside the project rail
  for administrators and keeps the chooser for users without host Health access.
  A persistent searchable project rail and a project
  directory expose Overview, Copies, Branches, Storage, History, Plan,
  Progress, Codex Usage, Performance, Deployments, Tests, Sketches, Decisions,
  and Project glossary without a second repository picker. Every feature link
  retains its owning project and exact repository or record parameters.
- **REQ-CONSOLE-03** (updated 2026-12-19) Health starts with collapsed local
  incidents and, for administrators, a comparison of this server and all
  directly registered servers. Show current status, CPU, used memory,
  free disk and queue counts. Distinguish stale or absent measurements from
  zero. Keep local capacity, history and repository attribution below.
  Unhealthy cards keep their
  natural height. Repository attribution becomes a labelled stacked layout at
  960 px and below, and every shared-storage category keeps its label and value
  visible without document-level horizontal scrolling.
- **REQ-CONSOLE-04** (2026-09-03, done): Tests keeps the run collection as
  its primary content, lets an administrator start development, pre-merge, or
  release validation with release selected by default, and places host-wide
  Capacity in a focused dialog showing learned/effective capacity, cap,
  active/waiting work, pause state, and last-adjustment evidence. Saving or
  clearing the cap acts immediately. While a run remains active, the collection
  refreshes without moving focus or closing dialogs; formal journey evidence is labelled
  pending, available with an image count, invalid, unavailable, or not produced
  from current retained state instead of exposing one unconditional action.
  Every authorized administrator action
  acts without a second confirmation dialog; destructive controls name their
  target and effect, and deployment removal has separate keep-data and
  delete-data actions.

- **REQ-CONSOLE-05** (2026-09-06): Tests exposes declared retained
  files independently of formal journey screenshots. Administrators can inspect
  native screenshots and text reports, page collections, and download the exact
  original file through the bounded, identity-verified artifact reader. Run
  history preserves each earlier test's actual identity and time when newer
  results have no files. Missing or expired files remain explicitly unavailable;
  selecting another run never reuses the previous run's files or test label.
  Wide and narrow, light and dark journeys cover preview, download, cancellation,
  permission failure, changed evidence, and exact retry. Completion requires
  verification with real retained files on the shared Console. Report previews
  show meaningful structured values with readable field and file labels and
  syntax highlighting, never raw XML markup, namespace/type wrappers or opaque
  hashes and generated identifiers. Preserve names, numeric precision, units,
  statuses and messages without invented interpretation. Repeated readable file
  names remain distinguishable, malformed or incomplete data has an honest
  preview-unavailable state, and original downloads remain byte-identical.

- **REQ-CONSOLE-06** (2026-12-02, done): Canonical project routes use
  `#/projects/<project_id>?view=<view>`. Legacy Plan, Test, Deployment, Glossary,
  and Agent Settings links resolve to the canonical project or global destination
  after verifying exact record ownership. An authorized repository without
  project membership remains addressable without being assigned to another
  project. A denied or unknown identity never widens scope.
- **REQ-CONSOLE-07** (2026-12-02, done): Changing project, repository, view, or
  exact record scope immediately makes the previous page inert and shows a
  loading state. The new page becomes actionable only after membership,
  permission, and record resolution complete. Aborted reads cannot repopulate
  controls from the previous scope.
- **REQ-CONSOLE-08** (2026-12-02, done): All project feature links and the
  project directory use the same grouped navigation model. Sketches is reachable
  from the project directory, while host-wide Storage, Health, Bugs, Feature
  requests, Agent hub, Shared glossary, and Administration remain global.
- **REQ-CONSOLE-09** (2026-12-22): Tests, Deployments, Usage and Performance
  share one searchable repository and worktree selector. Expand a registered
  source to see its authorized checkouts, including explicitly adopted copies.
  Bind a selected worktree to its physical repository and recheck both on
  navigation. Preserve the selection across these views. Never attribute a
  candidate's deployment or repository-wide measurements to that worktree.
  Show when separate measurements are unavailable.

## Public access (REQ-ACCESS, P5)

- **REQ-ACCESS-01** (P5, done): An invited user authenticates at the edge and accesses
  only granted deployments; grants bind to immutable deployment IDs.
- **REQ-ACCESS-02** (P5, done): Roles are exactly access / viewer / operator /
  administrator; no per-action permission matrices.
- **REQ-ACCESS-03** (P5, done): Revocation takes effect on the next edge/API request.
- **REQ-ACCESS-04**: Local agent calls via the Unix socket are independent
  of public deployment grants; the kernel peer UID is the caller identity
  and request bodies cannot assert identity (P1, in scope).
- **REQ-ACCESS-05** Agents running under a sandbox that denies socket
  syscalls can use the same protocol 3 CLI and MCP workflow without owner
  intervention. On client-side `EPERM` only, the client uses the daemon-owned
  bounded file bridge. The daemon derives caller UID/GID from the private
  request file owner, validates the same envelope and operation schemas, and
  publishes a private response file. No TCP listener, public proxy, second
  scheduler, or alternate authorization model is introduced. If bridge
  processing stops before the reply, the caller receives a bounded error
  and follows REQ-REL-07.

## Planning, completion ledger, and decisions (REQ-PLAN, Schemas 8, 11, and 13)

- **REQ-PLAN-01** (S8, done): DevCoordinator owns the single authoritative
  completion ledger. After diagnosis establishes a durable missing or
  regressed outcome within the intended task, create a `tasks` row only if
  the outcome is not already represented. Execution attempts belong in
  governed run history; failures and suggestions do not automatically create
  tasks, and passing runs do not automatically complete them. An analysis-only
  request does not authorize task mutations. A daemon or database error
  blocks the affected completion claim and never authorizes a file or
  chat-memory fallback.
- **REQ-PLAN-02** (S8, done): One task tree of arbitrary depth per
  repository (parents are summary rows), sized in estimated lines of code,
  with append-only permanent history: every mutation appends `plan_events`
  in the same transaction and no code path deletes planning rows.
- **REQ-PLAN-03** (S8, done): Plain language first — bounded required
  title/outcome (and decision title/body) written for a non-technical
  owner; `technical_note` is a separate agent-facing field the daemon never
  substitutes for the plain account.
- **REQ-PLAN-04** (S8, done): `plan.overview` returns bounded pages with
  independent task and release cursors. The complete plan includes every
  unfinished task, leaf-based release progress, owner requests for clarification
  and previews, and decision-summary state. Readers assemble all pages before
  reporting the complete plan. A separate read-only `task.search` searches all states,
  including dropped history, with literal title/outcome/technical-note matching,
  an optional state filter, up to 50 compact hits, and an immutable sequence cursor.
  Finding historical work never restores it to the active plan.
- **REQ-PLAN-05** (S8, done): The owner can move tasks between releases,
  reorder them within a release (mutable `position`, immutable `seq`), and
  drop them; each is an append-only transition (`release_move`, `reorder`,
  `status`).
- **REQ-PLAN-06** (S8, done): Delivering a release records a real
  deployment's evidence — commit, dirty flag, fingerprint, routed URL or
  leased host port — as a permanent snapshot that outlives generation
  pruning and deployment removal; a delivered preview is always reachable
  by URL or port.
- **REQ-PLAN-07** (S8, done): Decisions are per-repository, aspect-tagged,
  permanent, and support explicit supersession; agents load the rolling
  summary plus the last N; at 25 unsummarized decisions every decision read
  reports `summary_due` and the working agent stores the next summary — the
  daemon never generates text; all summaries are kept.
- **REQ-PLAN-08** (S8, done): Owner feedback from previews enters the same
  ledger as `user_feedback` tasks; the independent bug store remains
  coordinator-defect intake only.
- **REQ-PLAN-09** (S8, done) The owner and agents can find every recorded
  decision using PostgreSQL full-text search across the title, body,
  technical note and reference. The required search schema must be
  available at startup.
- **REQ-PLAN-10** (S8): `DecisionHistory.md` is retired in favor of the
  database: `devcoordinator2-tooling decision import` imports the existing entries with
  their `DC2-…` refs preserved, after which the file is a pointer stub and
  new DC2-repository decisions are recorded only in the database
  (owner-executed import).
- **REQ-PLAN-11** (S11, done): An administrator can mark any task as needing
  elaboration. The mark persists with the task and appends a permanent
  request event. Every repository-scoped planning, task, release, and
  decision response carries the complete outstanding request projection,
  independent of the compact task cap. An agent may clear the mark only in
  the same update that changes the task title or outcome into clearer
  owner-facing language; completion appends its own event.
- **REQ-PLAN-12** (2026-09-02, done): A due rolling decision summary is
  append-only administrative maintenance. An authorized working agent stores
  it directly without requesting another user approval; every decision and
  prior summary remains permanent.

## Reliability (REQ-REL)

- **REQ-REL-01** (P1, in scope): `devcoordinatord` and the stable edge are
  the only persistent control-plane services; periodic-task failures are
  isolated and never block test or deployment mutations.
- **REQ-REL-02** (P5, done): Edge routes remain available across daemon restarts
  from the last valid atomic route document.
- **REQ-REL-03** (P6, done): Bug intake works while the daemon, database, or edge
  is unavailable (independent store, open records only).
- **REQ-REL-04** (P1, in scope) Durable state uses atomic file replacement
  and PostgreSQL transactions. Losing disposable test or metric histories
  must leave deployments, routes, users, grants and persistent data intact.
- **REQ-REL-05** (P1, in scope): All subprocesses are argv arrays; no
  caller-authored shell strings anywhere.
- **REQ-REL-06** (P1, in scope): One shared protocol and result schema
  across CLI, MCP, and Console; model-facing responses stay small and
  reference files for detail.
- **REQ-REL-07** (2026-08-28, done) Losing a reply never cancels an
  accepted deployment change. If a socket or bridge returns zero bytes,
  the CLI and MCP report `daemon_unavailable`. Callers may repeat an
  ordinary read after recovery or reconnect a passive wait with its
  original identity. For a submitted write or a checkout removal receipt,
  inspect the original operation before taking further action. A missing
  reply alone never triggers a replay. Clients still reject malformed,
  oversized, mismatched and unsupported replies. HTTP/TCP readiness
  aborts promptly when a unit or container exhausts its restart policy.
  Recoverable restarts retain the configured readiness window.
- **REQ-REL-08** (P1, in scope): Coordinator recovery selects an explicit
  in-progress transaction, preserves the edge last-known-good route while
  state is reconciled, and does not report recovery complete until database,
  stable leases, route ownership, listeners, and edge generation agree.
- **REQ-REL-08** (2026-09-02, done): The three exhaustive audit skills
  resolve their installed direct links to the one root `full_repo_harness` in
  the canonical live checkout. No vendored harness tree, synchronization tool,
  standalone skill package, fallback import, or standalone-package validation
  remains.
- **REQ-REL-08a** Skill link reports identify the SHA-256 tree encoding.
  Independent tools must reproduce it across all six skills. Keep file pins,
  Git identity and the tooling release separately verifiable. Preserve older
  journals and backups on a mismatch, including during forced rollback.

- **REQ-REL-09** (2026-09-05): The daemon owns its local endpoint before
  opening persistent state or recovering work. Duplicate startup never removes
  an active endpoint or mutates the running instance. Losing the owned socket
  pathname restores reachability without restarting application work or
  cancelling accepted operations. Recovery and shutdown never remove a
  replacement socket, regular file, or symlink; local caller access remains
  unchanged. Linux watches directory events; other supported Unix platforms
  use one software-owned watcher at no more than 100 ms intervals.

- **REQ-REL-10** (2026-12-19) The focused Coordinator skill self-test must
  verify the shared policy in the same source tree. Load the complete bundle
  in manifest order and reject an over-limit combination even if every file
  fits individually. Report the reason without exposing the policy text.

## Phase 1 acceptance checklist (executed in this delivery)

1. `test start` confirms the process or its completion before acknowledging
   the launch. A slow observation preserves the same run and its actual
   result. An unconfirmed launch returns a terminal `test_start_failed`.
   A test command that runs and fails retains its failed result (REQ-TEST-01).
2. Equivalent requests attach. Different selections and changed source stay
   separate. A retry preserves a newer active run. Replacing the identified
   owner leaves exactly one unit and removes the old disposable directory.
   A stale replacement ID leaves the new owner intact (REQ-TEST-02).
3. Child process runs with all four UIDs of the caller (REQ-TEST-03).
4. A sleeping test with a short timeout ends `timed-out` with an empty
   cgroup; `test stop` ends `cancelled` with an empty cgroup (REQ-TEST-04).
5. `test status` carries only structured diagnostics and logical log
   references; catalogue-first tail/search/range/failure-context requests are
   bounded while their stored per-case streams remain complete
   (REQ-TEST-05, REQ-TEST-19 through REQ-TEST-22).
6. `summary.json` matches the schema and is replaced atomically under crash
   injection (REQ-TEST-06, REQ-REL-04).
7. Daemon killed mid-test and restarted: run is `interrupted`, unit
   stopped, never restarted (REQ-TEST-08).
8. Socket peer UID recorded on mutations; body-asserted identity ignored
   (REQ-ACCESS-04).
9. CLI and MCP return byte-identical result JSON for the same call
   (REQ-REL-06).
10. `scripts/check_no_instance_data.py` passes over all committed content
    (DC2-…-NO-INSTANCE-DATA).
