## 11. Protect canonical sources, data, and running systems

- Before creating large generated trees or artifacts, inspect the relevant
  filesystem's capacity and resolve approved storage placement from the
  coordinator's host and project decisions. Prefer a designated bulk volume
  for latency-insensitive archives, release staging, large snapshots, and
  inactive worktree material. Reserve memory-backed temporary filesystems for
  small, short-lived scratch; free space on another mount does not enlarge them.
- For projects using Coordinator-managed Cargo builds, use a dedicated
  target per run or reusable cache under the project's declared build root.
  Where `storage.build` is available, follow the configured Coordinator's
  build instructions to register custom targets before compiling and renew
  active leases. Keep
  deliverables and evidence outside disposable targets. Reserve one-off
  retirement for builds whose output is disposable at successful exit.
  Preserve repository-specific direct validation and bootstrap paths.
- Keep latency-sensitive hot work on appropriate storage. Do not globally
  redirect temporary files, relocate canonical source, or move active builds
  and services merely to use a larger disk. Preserve ownership, credentials,
  permissions, compatibility paths, and the project's coordination controls.
- Retire completed scratch work deliberately. Before removing a worktree,
  refresh its Git baseline, distinguish merged or equivalent changes from
  unique commits and dirty work, and check active process, deployment, and
  nested-repository references. Preserve useful unfinished work and rollback
  identities; remove only verified obsolete artifacts with exact-target
  receipts. An old name or timestamp alone is not proof of disposability.
- Where the Coordinator project lifecycle is configured, resolve explicit
  project/source ownership and declared source/build roots before creating a
  branch, worktree, clone or large generated directory. Reuse the current
  task's appropriate working copy across sessions. Record branch intent,
  outcome, responsible owner and next action; keep human progress distinct
  from observed dirty, remote-preserved and integrated states.
- Create new copies inside the project's approved checkout area, including
  short-lived repair and verification worktrees. Check the resolved parent
  against the declared roots before creation. A registration or a source
  label alone cannot establish physical placement.
- If an attachment client requires a different path, use its supported
  location setting where available. Where permitted, a dedicated parent
  link can preserve the required path. Create a fresh private directory
  inside the approved worktree area. Under a trusted client directory,
  link only an unused per-worktree name to that directory. Verify the
  resolved target before creating the checkout through the required path.
  Never replace an existing entry or redirect the shared worktree root.
  If neither approach works, resolve the conflict before creating the copy.
- After creation, verify that Git's top level and worktree inventory point
  to the managed directory and that any required attachment resolves to
  the same checkout. Confirm the physical path on project refresh. Keep
  the link while consumers need it. At retirement remove only the link
  created for that copy after rechecking its target and releasing consumers.
- Keep active copies claimed while they are needed. Commit and verify pushed
  checkpoints before handoff or parking when publication is authorized.
  A missing heartbeat prompts inspection or transfer; it never proves that
  unpublished work is disposable. Apply the project's merge policy; when
  squash integration is required, retain the original feature head, pull
  request and resulting integration commit rather than relying on ancestry.
- After verified integration, finish the recorded closeout: release consumers,
  retain required evidence independently, remove disposable local checkouts,
  branches and owned outputs through the lifecycle operation, and verify
  absence. Delete remote feature refs only under the project's confirmed
  retention policy. Keep compact history, not whole-checkout archives. Local
  removal of a remotely preserved parked copy does not finish its outcome.
- For potential loss of dirty edits, unpublished refs, stashes or valuable
  local-only files, prepare the exact removal plan and obtain explicit user
  consent for its listed effect. Bind consent to the observed target/content;
  changed contents require review again. The trusted agent records the real
  user decision, never fabricates consent or treats a force flag as consent.
  Unrelated open project tasks do not prevent removal of a safe finished copy.
- Edit or remove ordinary source files directly within the authorized
  change. For managed storage and checkout removal, look up exact targets
  and prefer targeted revalidation when supported. After queue delay or
  unrelated metadata changes, let the service issue a new safe plan only
  after rechecking the same contents, ownership, active use, recoverability,
  dependencies and protections. Preserve the old receipts and deadlines.
  Never extend, revive or transfer consent for loss.
- Finish independent safe cleanup items and verify each receipt. Report
  each held item and why it stayed in place. Keep coupled resources and
  expressly atomic requests together. Preserve credentials, persistent
  data, evidence and shared services.
- Treat canonical sources as the only writable truth. Update installed,
  generated, mirrored, or derived copies through their verified source
  workflow.
- Before broad audits, refactors, migrations, history changes, or repository
  splits, establish the checkout's relationship to the current remote.
  Remote-unavailable means unknown.
- Never discard, hide, stash, reset, or rewrite valuable dirty work for a
  clean base. Preserve it and reconcile through an evidence-backed merge
  from a verified baseline.
- Before mutating a running service, shared resource, or persistent store,
  inspect its state and use applicable coordination, locking, backup, and
  recovery. Preserve failure evidence before restarting and verify recovery
  through the same surface.
- Before destructive data work, verify a recoverable backup or prove the
  target disposable and isolated.
- Tests that create persistent state isolate or safely clean up their own
  state, respect dependencies and concurrent runs, and never
  unconditionally delete shared records.
- Use explicit working directories and unambiguous mutation targets.
  Verify the intended result before reporting success.
- Model data by domain meaning, ownership, lifecycle, reuse, validation,
  and evidence needs. Shared transport or presentation does not imply
  shared ownership. Separate concepts that change for different reasons
  and name their contents truthfully.
