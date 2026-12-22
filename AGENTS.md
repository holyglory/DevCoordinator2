# DevCoordinator2 Repository Instructions

These instructions apply to every coding agent working in this repository.
The universal cross-repository policy is `reference/universal/AGENTS.md`.

## Project independence

- Implement behavior for every project through the same declared settings,
  capabilities, verified ownership and evidence. Never branch on a particular
  consumer's name, domain, ID, directory layout or host. A folder name alone
  cannot establish project membership. Keep local inventory and one-time
  repair details in the registry and private evidence.
- Reproduce reports with disposable projects. Vary names, paths and settings
  independently. Include a case where similar-looking resources have different
  owners. Check shared callers for the same assumption before handoff.

## Canonical checkout and worktrees

- There is exactly one live canonical source for the daemon, edge, command
  line, six agent skills and universal policy. Resolve its current path from
  the active verified installer state with the source-owned tooling command
  `sudo devcoordinator2-tooling install location`; its default manifest is
  `/etc/devcoordinator2/install-manifest.json`. The command verifies the release
  binaries and current clean-main checkout. Do not infer canonical ownership
  from this working directory, a cached path, a symlink or an older receipt.
  Until installed tooling has this command, use the verified integrated tooling
  executable, or inspect `install verify --manifest` for that installed manifest
  and run `install preflight --source-root` for its returned root.
- Before the reviewed handoff, that source is `/home/DevCoordinator2`. The
  project layout's expected destination is
  `<configured-source-parent>/devcoordinator2/repos/devcoordinator2/primary`, with development
  copies in the adjacent `worktrees/` directory. The active manifest remains the
  path authority; a planned destination is not a second canonical checkout.
  During an active installation, preserve both transaction-bound paths and the
  installer owner's window rather than advancing either source.
- Keep that checkout on a clean `main` exactly fast-forwarded to
  `origin/main`. Fetch before consequential repository-wide work.
- Before advancing the live checkout, check which files the running edge
  serves. If it still reads the checkout, follow `docs/cutover.md` and use
  `install repair-edge-source` to pin it to the installed release first.
  Verify an authenticated test URL and the matching Console assets. Leave
  an existing verified pin in place until the installer switches releases.
  After a pause, handoff or concurrent installation, repeat the check against
  the actual running edge before advancing main. Verify both the edge script
  and Console directory for the installed revision. A previous receipt or
  a response header alone cannot establish the active source paths.
- Develop in a separate linked worktree and merge through Git. Never stash,
  reset, clean, rebase, or develop directly in the live checkout.
- New feature branches have a recorded intent, linked outcome and responsible
  owner in the Coordinator project registry. Finish each coherent increment
  through a squash-merged pull request; record the original head and resulting
  main commit. Verify remote integration before retiring the exact local
  worktree and local/GitHub feature refs. Do not retain whole-checkout archives.
- Keep project copies and their build outputs under the declared source/build
  roots once that project has migrated. Until its explicit migration, retain
  known locations and account for them; do not independently move a live or
  shared checkout. Changing the current canonical path requires the reviewed
  project migration and installer workflow.
- A dirty, stale, non-main, or non-fast-forward live checkout blocks service
  restart and readiness.
- Follow an active project refresh by job ID. Use the published branch heads
  as they arrive, verifying the exact repository and commit. Keep unknown
  checkout and remote details unverified until their inspections succeed.
  Resolve terminal failures before requesting another observation.
- For managed cleanup, resolve current IDs and revisions from the registry.
  Use targeted revalidation for supported artifacts. A delay or unrelated
  revision can trigger a fresh review of the same safe action. Keep original
  receipts and deadlines. Never renew expired loss consent. Verify per-item
  results, keeping dependent resources and requested atomic batches together.
  Follow the original job through late revision checks. Preserve its
  `refreshed_plan_ids` and inspect missing Git evidence before any new review.
  Confirm each checkout's current `fully_removed` result and `receipt_id`
  before branch retirement. Preserve partial results for inspection.
  For configured output check the closest owner and all enclosing Git
  protections. Preserve tracked source and revalidate a legacy observation
  without transferring disposal authority.
  If disposal registration is unconfirmed, read the current artifact and
  verify ownership, revision and protections before any new decision. Never
  replay the registration to discover its outcome.
  Ordinary authorized source changes and file removal use the normal Git workflow.
- Obtain or renew protection before using a managed build. During read-only
  revalidation, keep all current targets protected through at least their
  existing expiry. For a conflicting claim, use the actual job named in the
  recovery option. Check the target again after the wait. If the owner
  cannot be confirmed, inspect the artifact and retain the protection.

## Shared DevCoordinator2 test surface

- DevCoordinator2 is always a non-production test environment for its own
  development. Its existing Console server and port are the default shared UI
  preview surface; agents do not need to ask whether they may publish an
  in-scope preliminary UI correction there.
- Keep one shared server on the same port. Do not create per-agent preview
  servers or ports.
- Assume concurrent agents are working on different pages or URLs unless the
  assigned work or discovered edits show otherwise. They may update the shared
  test surface concurrently and must preserve one another's changes.
- Different pages or routes remain non-conflicting when their implementations
  occupy distinct symbols or source regions inside one file. Coordinate only
  an actual overlapping symbol, hunk, shared component, or incompatible server
  mutation.
- Keep the server running and expose asset-only changes through reload or
  revalidation. When a restart is genuinely required, coalesce the current
  shared changes into one restart so agents do not restart over one another.
- Preserve the canonical clean-main requirement. When serving unmerged UI
  changes, direct the shared server at a designated shared development
  worktree rather than editing the current canonical checkout.
- The test-server designation authorizes rapid preview and verification. It
  does not make persistent data, credentials, authorization controls, or
  root-service state disposable.

## Mockup-backed UI handoff

- Use the shared Console preview as the rendered target for every
  mockup-backed UI change. After implementation, run the active
  `$product-design:audit` contract against the confirmed source mockup with
  matching states, viewports, themes, density, and content.
- Keep the paired source/rendered captures, findings, comparison history, and
  final result in project `design-qa.md` and Coordinator evidence, linked to
  the same audit run. Fix and re-audit every P0-P2 finding before final
  handoff; documented P3 polish may remain as follow-up work.
- An unavailable approved mockup, capture, audit, or unresolved P0-P2 finding
  blocks final handoff. A change without a confirmed target follows the
  universal gate's applicability rules. Keep the shared server available and
  describe previews with outstanding audit work as preliminary and incomplete.

## Sketch scope and history

- New sketch records must identify one surface/window, state, theme, viewport,
  and the controls depicted inside that window. Do not publish contact sheets,
  multiple windows, or combined theme/state alternatives as one mockup file.
- Require the agent-authored initial description and searchable design context
  at publication. Later comments or adjustment instructions append context
  revisions while preserving the initial text and every rejected option.
- Use the explicit Coordinator continuation set for implementation and audit.
  Multiple selected options may continue together; legacy records remain
  historical and cannot be used as the current source.

## Authoritative project context

- Read `security-assumptions.md`, relevant requirements, and applicable
  recorded decisions, user feedback, and durable corrections before
  consequential work. Read `plan.overview` through the last page. Advance
  `after_sequence` and `after_release_sequence` independently, keeping the
  last position of the shorter list until both lists finish. Include owner
  requests from each page. Use `task.history`, `decision.tail` and
  `decision.search` to check resolved feedback and standing corrections.
- DevCoordinator2's database is the only completion ledger and decision
  history. Keep unfinished feedback in its task ledger and confirmed
  repeatable corrections in aspect-tagged decision records, linked to the
  relevant feedback and preserved after fixes. Use the generic `devcoordinator2 call` interface with
  `plan.*`, `task.*`, and `decision.*` operations; never create or update Markdown ledger mirrors.
  Historical files are reference material, not a fallback authority.
- A preview deployment's `status: delivered` result records release metadata
  only. Delivery clocks require a qualified `release.deliver_evidence` receipt
  and the receipt ID must be recorded against the matching target; a release
  ID, deployment health result, or full journey bundle is not a substitute.
- Use the installed Coordinator only for other repositories' governed runtime
  work and for ledger/decision operations. Never use it to test, install,
  deploy, roll back, or validate DevCoordinator2 itself.

## Skill and policy ownership

- This repository is the only writable source for these six skills:
  `dev-coordinator`, `formal-web-ui-verification`, `full-repo-audit`,
  `full-repo-test-coverage-audit`, `ui-implementation-audit`, and
  `user-journey-docs-audit`.
- `reference/universal/AGENTS.md` is the only universal policy source. Root
  `AGENTS.md` is repository policy and must not be installed globally.
- Installed skill and policy entries are direct absolute symlinks into this
  checkout. Preserve unrelated runtime entries and use the reviewed link
  transactions exposed by the source-owned `devcoordinator2-tooling skills links`
  and `devcoordinator2-tooling skills policy` commands.
- Verify installed skill links, the approved Git tree, file bytes and modes
  separately from the tool release. Use the versioned format in
  `docs/skill-fingerprints.md`. Keep historical fingerprints as observations.
  Preserve the transaction and backup if their contents cannot be verified.
- Shared policies, skill contracts, generated prompts, and generic
  documentation remain runtime-neutral. Runtime names belong only in factual
  installation adapters, provider metadata, product integrations, or history.
- Product Design audit and design-QA contracts are resolved through the active
  plugin catalog. Do not edit installed plugin copies.

## Skill development

- Reproduce a changed detector or workflow gap before editing it.
- Keep each `SKILL.md` authoritative and mirror enforceable behavior in its
  self-tests.
- When a code change also updates the shared instructions, run the focused
  Coordinator skill self-test on the combined tree before integration. It
  reads every policy module. Preserve the 120 KiB total limit and all
  safeguards by removing duplication when necessary.
- Detector changes need realistic must-catch cases and false-positive guards.
- Keep `rust/tooling/` as the one shared source for audit builders, verifiers,
  evidence handling, and self-tests. Audit skills invoke the installed
  `devcoordinator2-tooling` binary; do not create vendored or standalone
  copies.
- Do not edit installed skill copies; change this repository and verify the
  direct links.

## Validation

- Run product lint/tests directly from this repository.
- Exercise message paging through a full page, a resolved cursor and a later
  reminder. Verify claim expiry, repository isolation and receipt completion
  with isolated fixtures. Never claim real messages for a test.
- Diagnose lost deployment routes in isolated fixtures. Verify the exact
  withdrawal guard, genuine apply failures, protected refusals and any
  same-generation recovery advice. Preserve original ports, leases, finite
  service receipts and evidence. Never exercise route loss on a live service.
- For agent routing changes, exercise the current instruction and settings
  through real dispatch. Check automatic catalog discovery, repository copies,
  saved exceptions and stale selections in isolation. Keep live profiles intact.
- Exercise test admission and recovery in isolated fixtures. A matching run
  covers the same source, configuration, selection, tier and proof. Preserve
  different requests through contention and require explicit replacement of
  the identified run. Test focused runs with unrelated invalid drafts, stale
  retry evidence and current dependencies. Full release checks still apply.
- Exercise both private project profiles on disposable examples with real
  save and reopen processes. Include hidden files, executable bits, inert
  binary samples, tracked and untracked inputs, transient files, changed
  metadata and refusal of stale proof at delivery. Keep all
  private product projects and profiles untouched.
- Verify remote admission in a marked, isolated instance with an occupied
  local slot. Check the non-executing preview, exact policy, waiting time,
  host and resource conflicts, revocation and administrator limits. Keep
  local work on ordinary admission. Never send a fixture to a real remote
  host or change live capacity to simulate a queue.
- Exercise scans and targeted revalidation with long tests waiting for
  capacity. Compare progress for both kinds of observation and admission
  of the next test. Cover a single slot, busy and idle hosts, urgent
  removals, checkout reviews, pressure, cancellation and shutdown. Preserve
  the original jobs and verify cleanup evidence independently of progress.
- For direct execution, run a disposable worker and controller with private
  fixture storage. Check recursive and exact results, a directory in place
  of a file, safe siblings, old peers, review holds across restart and
  digest-bound recovery. Never use a real remote destination for a test.
- Before complete skill validation, run the Rust workspace checks and build the
  release `devcoordinator2`, `devcoordinator2-tooling`,
  `devcoordinator2-executor`, and `devcoordinator2-migrate-authority` binaries, including the tooling self-test fixture
  feature. The skill validator uses only the executor's `run-local`
  self-validation surface; it never self-hosts through the installed daemon.
- Run `devcoordinator2-tooling skills validate run` for the six-skill, policy,
  canonical ownership, Python-free, and browser matrix. It submits one strict
  schema-2 plan to the Rust executor; cheap policy, privacy, and ownership
  preflights invalidate expensive checks while unrelated siblings remain
  all-settled. Read bounded failures from its receipt and keep complete
  logs/report in the named `.devcoordinator/agent-validation/` run directory.
- The Formal Web UI self-test runs after the other skill self-tests because it
  measures a strict local response threshold; this is a concrete shared-host
  measurement conflict, not a general reason to serialize validation.
- Keep complete verbose output in cold logs and report bounded failure indexes.
- Finish finite diagnostic passes after ordinary failures, batch fixes, then
  rerun the complete relevant pass.
- Run the feature-gated `devcoordinator2-root-acceptance` binary only on Linux
  with explicit candidate daemon/executor paths and a new empty external work
  root. It owns one unique `devcoordinator2-rustint-*` systemd/Docker namespace,
  finishes all safe scenarios, and removes only marker-bound fixtures. Never
  aim it at the installed daemon or live state.

## Security boundary

- The live checkout is writable only by mutually trusted accounts controlled
  by the same owner. Its verified, commit-stamped Rust daemon binary executes as
  root when the daemon starts.
- Review `security-assumptions.md` before changing this trust model, adding a
  writer, or making repository writers mutually distrusting.
- Secrets, credentials, private instance values, and live evidence never enter
  source, prompts, normal results, indexes, or Coordinator-generated logs.
  Governed commands must not print them: their byte-complete stdout and stderr
  are private cold evidence disclosed only through explicit bounded log tools.
