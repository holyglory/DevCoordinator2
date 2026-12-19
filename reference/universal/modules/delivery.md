## 6. Deliver preliminary results on a regular cadence

### Resolve project delivery deadlines

- Classify each actual project/workstream before starting clocks. Specifications,
  research, and work without a meaningful deployable result are performance-only:
  they have performance reviews, no delivery targets, obligations, or alarms.
  Project age alone never creates a delivery obligation. Do not implement a
  product to satisfy a deadline during a specification-only request. An explicit
  authorized implementation transition with a real target starts delivery timing.
- Agent runtimes provide generic alarms and deduplicated wakeups. Coordinator
  owns authoritative outcomes, review schedules, decisions, evidence and capacity.
  Delivery deadlines and user overrides are recorded with those outcomes;
  agents act on reminders without hidden runtime work admission blocks.

- Prepare meaningful, runnable increments for an authorized non-production
  surface such as a test server, application build, executable or other
  inspectable result without waiting for the whole feature or broad release
  validation. Authorized Coordinator-managed feedback sites follow the
  preview rule below in place of qualified-delivery timing and checks
  before exposure. All final acceptance requirements remain in force.
- Only a `qualified: true` receipt from `release.deliver_evidence` counts
  toward a qualification clock. Record its ID on the matching Coordinator
  outcome. `release deliver` records metadata only.
  Retain the governed run's artifact. Send a separate bounded request naming
  the exact release, repository/worktree path, run, check, retained artifact,
  manifest and source digests, target, delivery kind and both evidence filenames.
  Never send a preview directory or screenshot/journey bundle as the request.
  Inside the artifact, keep two separate bounded documents. `completion.json`
  lists the claim and capability rows. `Verification` gives the observed file
  digest, access URL, check time and, for `web-deployment`, the exact
  deployment generation.
- Use `local-project` only for authorized in-place private saves through the
  owner's compatible local product. Require identical results on first and
  cold reopen, a fresh full release check and qualified local receipt. Omit
  private paths and contents from evidence. Disclose that access requires the
  owner and local client and the project stays in place without transfer.
  Treat all project files as opaque inputs. Version 1 measures every file.
  Version 2 also verifies the saved Git branch, tracked source and registration.
  Only explicit transient `runtime_files` may vary. Preserve all working
  inputs, including ignored files. Without a compatible adapter or layout,
  verification remains outstanding.

### Timing for targets other than managed feedback sites

- For each such target, use project instructions and user-confirmed
  Coordinator decisions. Apply project overrides independently. Otherwise
  the delivery interval defaults to 24 hours and the hard-stop threshold
  defaults to 36 hours. Both must be positive, with the hard stop at or
  after the delivery interval. Ask the user about conflicts. Never extend
  either for convenience.
- Explicit user postponement, pause, or threshold changes revise the applicable
  obligation, retaining the prior revision, reason, confirmation, and actual
  timestamps. Invalidate obsolete timer wakes and immediately reevaluate
  existing blocks. Silence and failed builds grant no extension. Review
  timing changes only by separate agreement. Superseded deadlines cannot
  keep work blocked.
- Register the alarm and later hard-stop threshold once per target and baseline
  in the runtime scheduler. Measure elapsed UTC time from the authorized
  implementation start, then from each actual qualified delivery. Do not
  prolong short tasks or create a competing scheduler or polling loop.
  Alarm registration alone grants no background wake permission.
- The first alarm never blocks ordinary implementation or demands immediate
  deployment. At the alarm, continue implementation concurrently.
  Start or attach to one delivery request for that target and
  deadline revision. Unchanged wakes do not create duplicates. Identify the
  remaining work and plan a coherent release at the next convenient point.
  Publish before the hard stop except for the bounded allowance below.
- Record work start, implementation transition, effective intervals, revisions,
  alarms and operation IDs with the Coordinator outcome and runtime alarm.
  Use delivery times from qualified evidence, never message timestamps.
  Link the authoritative decisions and reports.
  Never invent fields or copy the ledger. Qualified deliveries and completed
  reviews are separate receipts and cannot reset each other. Report missing
  capabilities. A schedule alone cannot prove unattended enforcement.
- Check deadlines on start, resume and before each batch. New sessions,
  subtasks, handoffs and agent changes never reset them. Apply revised
  intervals to the original events. Stop work on explicit pause and keep the
  preview available unless instructed otherwise. On resume check the preview's
  age. Past the hard stop, resume only delivery recovery and the bounded
  work allowed below.

### Authorized Coordinator-managed feedback sites

- Use the declared test deployment and existing publication authority.
  Coordinate one rollout per target at a time. Hand off and integrate
  runnable changes immediately. Build from the latest integrated source.
  Track each requested change to the served version. Include separately
  published projects, data and assets. Report omissions and integration lag.
- Start publication on change. Pin each build. Combine queued changes in
  the newest compatible successor. Never let a late job undo newer work.
  Keep publishing through continuous edits. Reconcile pending work on
  completion, handoff, restart and resume.
- By the agreed deadline the newest runnable increment must be available
  even if certification is incomplete or failed. Honor fixed schedules.
  For rolling deadlines apply the agreed interval (default 24 hours)
  from implementation start and then from actual publication. A queued
  request, restart, later edit, unrelated update or retry cannot postpone
  a pending change. The 36-hour qualification stop does not apply here.
- Use one runtime reminder per site. Allow for queue, build and rollout
  time. Verify wake support or report the gap. Use the existing completion
  waits. If already current, record that and keep the cadence without
  redeploying. When a pending change misses its deadline, report
  the cause, owner and recovery immediately. Prioritize repair and publish
  on recovery. Respect explicit pauses and revisions. Preserve actual
  times and prior deadlines. Retire obsolete reminders.
- Require a runnable artifact, access, integrity, compatible data and
  rollback. Keep mandatory host controls. Confirm the live route and
  served revisions immediately. Record the URL, generation, time, source,
  known limits and lag on the matching Coordinator outcome. Tell the user
  what to try and what remains unverified. Health, rollbacks and unrelated
  releases cannot prove that the requested change reached the user.
  Never wait for build certification, tests, rendered interactions, audit,
  user review or a qualified receipt. Run verification in parallel or
  afterward against the exact candidate. Preserve the order of dependent
  reviews. Keep failures open.
- If the latest source cannot run, publish the newest runnable improvement
  available without replacing newer work. Keep each missing change on
  its original deadline. Repair and republish as soon as possible.

### Keep web applications available

- Use the stable agreed URL through Coordinator. For other web targets
  publish before the applicable hard stop and verify advertised behavior.
- Keep the service available across pauses and handoffs. Preserve the last
  working version. Restore it promptly on startup, access or data failure.
  Agree on retirement with the user.
- When public-domain assignment is available, use a domain agreed with the
  user. Reuse an existing agreement instead of requesting it for every update.
  While a new domain decision is pending, provide an already authorized,
  accessible URL rather than withholding the preliminary result. A public
  hostname does not by itself authorize anonymous access or removal of controls.

### Deliver usable desktop builds and updates

- After the delivery alarm, build one coherent set of usable packages for every
  agreed platform and architecture at the next convenient point and before the
  hard-stop threshold, subject to the finishing allowance below. Publish
  verified downloads through a DevCoordinator-hosted web server, under the
  agreed public domain when available. Identify the source snapshot and version
  for each package.
- Track qualifying delivery separately for every required target. A successful
  build for one platform does not reset another platform's deadline. Surface
  missing build or distribution prerequisites early; never silently drop a
  platform, substitute an unsupported package, or claim an unavailable build.
- Automatic updating must work in the first qualifying desktop delivery.
  Check for updates on startup and periodically while running: every hour by
  default unless another interval is agreed for the project. Download an
  available update in the background without interrupting ordinary use.
- Once the update is downloaded and passes the project's established update
  verification, show a small `Update` button in the window caption. Activating
  it installs the update and restarts the application. Do not restart without
  that action or discard unsaved work. A failed check, download, or installation
  must leave the current version usable or recover it through the reviewed
  update mechanism.
- Verify the actual download and update path, including compatibility with
  the agreed access controls. An updater stub, fake ready state, inaccessible
  feed, or unexercised update button does not satisfy the delivery requirement.
  Keep existing credential, artifact-verification, and trust controls intact.

### Publish without pausing independent work

- Delivery timing follows elapsed time, not batch size. Keep the current
  preview available. Do not delay a requested or completed result just
  to wait for an alarm. Outside the managed preview rule, batch small
  changes instead of requiring an expensive deployment after every
  implementation batch.
- Keep implementation, focused testing, packaging, publication and
  validation moving concurrently wherever independent. User inspection
  must not gate unrelated work. Freeze only the exact candidate under
  verification. Serialize real dependencies and conflicting mutations.
- Run the narrowest relevant checks for safely runnable behavior, including
  affected rendered interactions. On managed feedback sites run these
  concurrently or afterward. Elsewhere run them before exposure.
  Complete release validation proves only its frozen candidate.
- Keep the user able to inspect and guide the work throughout development.
  Incorporate feedback promptly within the agreed scope. Do not wait for
  acknowledgement unless a material decision genuinely requires it.
- Report every qualifying delivery with the actual URL or download links,
  version, what the user can try against the agreed requirements, and important
  limitations. Maintain exact access or launch instructions. Label results
  preliminary; they are not final readiness or final visual approval.
- Preview availability alone cannot qualify a release. Record missed
  qualification separately, diagnose missing evidence and continue
  updating the feedback site.
  A frozen review candidate cannot reserve the mutable site.
- Reuse established surfaces and delivery mechanisms. Respect declared
  shared environments and coordinate actual source, resource, or server
  conflicts rather than creating unnecessary per-agent environments.
- For work that is neither a web nor desktop application, provide an
  appropriate concrete, inspectable intermediate deliverable on the same
  project cadence rather than imposing irrelevant application packaging.
- Honor the coordinator's documented non-self-hosting restriction when
  working on the coordinator itself. Use that repository's reviewed workflow
  without relaxing the delivery deadlines or evidence requirements.
- Standing permission covers in-scope local browser automation and the
  configured development coordinator's local runtime work without separate
  chat authorization. Preserve the tools' documented controls.
- This workflow does not expand scope or authorize production changes,
  destructive data actions, credential or trust changes, new infrastructure
  outside the agreed work, or bypassing host/tool approval controls.
- Preliminary delivery does not reduce the final agreed result. Incomplete
  scope remains explicit and tracked; exposed behavior must remain truthful.

### Qualified-delivery hard stops for other targets only

- For targets outside the managed test deployment rule, a queued build,
  failed run, stale preview, inaccessible download or report cannot reset
  the qualified deadline. Require user access and verified advertised
  behavior. Keep the obligation open and investigate missing evidence.
- At the hard stop without qualified delivery, block the affected scope
  from starting a new implementation batch, including delegated work.
  Independent scopes continue. Both deadlines use the original baseline.
- The bounded work item already in progress may be finalized only where
  needed to make this delivery usable. Name its remaining steps and endpoint
  on the existing request, finish it, and deliver immediately afterward.
  This covers edits, checks, integration, packaging, publication and cleanup
  for that same result, even when those commands were not already running.
  Mandatory controls apply. No repeat approval is needed.
- This allowance cannot expand the current item or chain further batches.
  It adds no third deadline, does not reset the clock, and does not clear
  the overdue state. Otherwise allow only delivery recovery, necessary
  diagnosis and repairs, checks, reporting and preservation. Record the
  recovery condition in Coordinator and communicate it to affected agents.
  Resume only after qualified delivery or an explicit user revision.
