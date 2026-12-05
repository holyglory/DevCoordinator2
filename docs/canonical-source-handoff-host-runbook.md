# Canonical-source handoff on this host

After integration and normal release qualification, use the existing installer
slot to move this host's canonical source. The current source is
`/home/DevCoordinator2`; its installed
release base is currently `/home/DevCoordinator2/target/coordinator-releases`.
The approved build parent is `/mnt/build-storage/projects/devcoordinator2/builds`.
Substitute the reviewed new canonical checkout and private operation inputs.
The expected source layout is
`<configured-source-parent>/devcoordinator2/repos/devcoordinator2/primary`, with linked
development copies in the adjacent `worktrees/` directory. A planned path is
not current authority: resolve the single current canonical checkout from the
active verified manifest using the integrated tooling:

```sh
sudo devcoordinator2-tooling install location
```

Before that command is installed, use the verified integrated tooling executable
or the older supported `install verify --manifest
/etc/devcoordinator2/install-manifest.json` plus `install preflight --source-root`
for the verified returned path. During an active cutover, preserve the installer
owner's source bindings and finish that transaction before another source change.

**Two activations are required for the current installation.** A handoff rejects
both installed and candidate executable paths inside the moving source. The
first activation switches to a newly built external release while the source
stays at its old path. The second activation moves source and selects a fresh
candidate authority using those same external binaries. If an installation
already uses external binaries on both sides, only the second activation is
needed. Manually renaming the executing release tree, rewriting its manifest,
or inserting an old-root compatibility symlink is not a supported shortcut.

## Prepare the integrated source and external release

First reconcile any disagreement between the protected installed manifest and
the independently observed running release. A verified older manifest proves
its recorded files, not the daemon currently executing. Match the live process
start identity and executable inode, effective service fragments and drop-ins,
active executable links, all four freshly hashed and stamped binaries, and
protected source lineage. A build-user-owned manifest beside a release is an
untrusted inventory until those independent proofs support the separate
source-owned active-release recovery procedure and its private receipt.

Keep runtime adoption distinct from authority activation. The protected native
authority marker and its existing transaction may still correctly describe an
earlier database activation. Preserve that marker and historical receipts, and
retain the original protected manifest byte for byte in private repair history
before replacing the active manifest. Do not rewrite authority lineage
to describe a binary-only change. Complete the separate active-release recovery
workstream before using the recorded prior release for this runbook's first
activation. Ordinary `install verify`, `install location`, `repair-edge-source`
or a new activation are not substitutes for reconciling that drift.

Coordinate the sole installer slot. Inspect the current native drain/owner and
active work immediately before any publication or canonical fast-forward;
`/run/devcoordinator2/test-drain.json` belongs to that existing admission boundary.
Do not remove its marker, cancel another owner's operation, or advance canonical
source while that operation is active. Follow the repository's normal fetch and
fast-forward workflow, preserving dirty work in linked worktrees. The resulting
old canonical checkout must be clean `main == origin/main` at the integrated
commit throughout both activations.

Use these names in an operator shell outside the source and linked checkouts:

```sh
DC2_OLD=/home/DevCoordinator2
DC2_NEW='<APPROVED_NEW_CANONICAL_CHECKOUT>'
DC2_BUILD_ROOT=/mnt/build-storage/projects/devcoordinator2/builds
DC2_OPERATION='/var/lib/devcoordinator2/cutover/<PRIVATE_OPERATION_ID>'
DC2_MANIFEST="$DC2_OPERATION/candidate-install-manifest.json"
DC2_ACCEPTANCE="$DC2_OPERATION/candidate-acceptance.json"
DC2_FIRST_TX="$DC2_OPERATION/external-release-activation"
DC2_MOVE_TX="$DC2_OPERATION/source-handoff-activation"
DC2_HANDOFF="$DC2_OPERATION/source-handoff-request.json"
```

The operation directory is a new private root-owned child under the supported
`cutover` history directory. The two transaction leaves must not exist before
their activation commands. Retain credentials and database configuration in
their existing private locations; none is a command-line value here.

If the installed tooling does not yet support `--build-root`, bootstrap the
integrated source-owned tooling as the checkout's non-root build owner. Use a
new external output directory and the real merged commit:

```sh
env DEVCOORDINATOR2_SOURCE_COMMIT='<INTEGRATED_COMMIT>' \
  CARGO_TARGET_DIR="$DC2_BUILD_ROOT/installer-bootstrap-<INTEGRATED_COMMIT>" \
  /usr/bin/cargo build --locked --release \
    --manifest-path "$DC2_OLD/Cargo.toml" \
    -p devcoordinator2-tooling --features selftest-fixtures
```

Set `DC2_BOOT_TOOLING` to that exact generated release executable. Verify its
embedded commit before invoking the reviewed root installer. Then use the new
supported build path; this builds a fresh versioned bundle rather than moving
the active old executable files:

```sh
sudo "$DC2_BOOT_TOOLING" install preflight --source-root "$DC2_OLD" --fetch
sudo "$DC2_BOOT_TOOLING" install build \
  --source-root "$DC2_OLD" \
  --build-root "$DC2_BUILD_ROOT/coordinator-releases" \
  --manifest "$DC2_MANIFEST"
```

Select `DC2_TOOLING` from the manifest's `devcoordinator2-tooling` entry. All four
binary entries must name the new external bundle and must match its actual
commit, size and SHA-256. Keep this bundle immutable through qualification and
both activations. Qualify these exact normal binaries with the complete
repository release checks and root acceptance. Retain the real root-owned
mode-0600 candidate acceptance document; do not fabricate it from an old report
or use the development rehearsal's fixture input document.

## Activate external binaries while source remains old

```sh
sudo "$DC2_TOOLING" install verify --manifest "$DC2_MANIFEST"
sudo "$DC2_TOOLING" install plan --manifest "$DC2_MANIFEST"
sudo "$DC2_TOOLING" install activate \
  --candidate-manifest "$DC2_MANIFEST" \
  --candidate-acceptance "$DC2_ACCEPTANCE" \
  --transaction-dir "$DC2_FIRST_TX" --yes
```

This first cutover snapshots the old unit files, manifest, direct executable
links, private environment bindings and authority selection before changing
them. Its pre-admission rollback still finds the old binaries under
`$DC2_OLD/target/coordinator-releases`, because source has not moved. The source
and agent skill/policy links continue to name `$DC2_OLD`; the daemon and CLI
executable links now name the external bundle. Verify those actual unit and link
targets, daemon/edge source identity, routes, critical journeys, authority
history and persistent clients through the normal release workflow.

Retain fresh live acceptance after this activation, reconnect persistent stdio
clients to the new executable, and finish its finalization before proceeding:

```sh
sudo "$DC2_TOOLING" install finalize \
  --transaction-dir "$DC2_FIRST_TX" \
  --live-acceptance '<PRIVATE_FIRST_LIVE_ACCEPTANCE_JSON>' --yes
```

Do not rename or delete the old release base as part of this phase. Its files
remain accounted historical artifacts. Once the first activation admits writes,
its old database/binary snapshot is not permission to roll the installation
backward; recovery must preserve admitted writes.

## Review the exact source handoff

The new checkout must be absent, on the same filesystem as `$DC2_OLD`, below
every owning project's declared source root, and reachable through real parent
directories. The existing edge account must already have traversal to those
parents. Its read-only source access remains confined to the approved source
trees; a broad parent permission change is not implied. Dirty canonical main,
mounts, active deployments, project jobs, storage leases and processes using any
affected source or common Git metadata must be resolved under their existing
controls.

When an existing process only holds its working directory in the moving checkout,
include its exact checkout path and kernel process identity in
`relocation.additional_cwd_readers`. Specify the PID, boot ID, start ticks and
all observed inotify watch paths. The installer can also retain a reader in a
separately registered, stationary linked checkout. Every reader is rechecked
across the physical move. Open source files, mappings, and unlisted activity
still require the normal resolution. A request using this option preserves the
old source name with an atomic symlink exchange. Rollback restores the original
directory and removes the transaction's exact symlink.

Read the exact registered project/repository/worktree IDs and current checkout
revision through the authoritative project metadata operations. For example:

```sh
devcoordinator2 call project.checkout.get --params-file '<PRIVATE_CHECKOUT_REFERENCE_JSON>'
```

Enumerate the retained installation-owned source snapshots and verify each
existing pin without changing the edge:

```sh
sudo "$DC2_TOOLING" install inspect-source-snapshot \
  --source-root "$DC2_OLD" \
  --checkout '/var/lib/devcoordinator2-sources/<PIN_COMMIT>' \
  --source-commit '<PIN_COMMIT>'
```

The returned `PinnedSource` objects are the request's `installer_snapshots`.
Include all retained installer pins; ordinary linked worktrees remain registered
worktrees rather than installer snapshots. The second activation automatically
adds its new exact prior-source rollback pin. Missing or mismatched snapshots
remain refusals. Do not run `repair-edge-source` merely to collect these values:
that operation changes a serving edge, while this inspector is read-only.

Create `DC2_HANDOFF` as an owned mode-0600 JSON file, using the fresh installed
manifest hash after phase one and exact existing agent pointer targets:

```json
{
  "schema": 1,
  "expected_installed_manifest_sha256": "<SHA256_OF_CURRENT_INSTALLED_MANIFEST>",
  "relocation": {
    "project_id": "<PROJECT_ID>",
    "repository_id": "<PHYSICAL_REPOSITORY_ID>",
    "worktree_id": "<CANONICAL_WORKTREE_ID>",
    "old_path": "/home/DevCoordinator2",
    "new_path": "<APPROVED_NEW_CANONICAL_CHECKOUT>",
    "expected_checkout_revision": 0,
    "idempotency_key": "<UNIQUE_SOURCE_HANDOFF_KEY>"
  },
  "skill_roots": ["<EXISTING_ACCOUNT_AGENT_SKILLS_DIRECTORY>"],
  "policy_targets": ["<EXISTING_ACCOUNT_AGENT_POLICY_LINK>"],
  "installer_snapshots": ["<REPLACE_WITH_VERIFIED_PINNED_SOURCE_OBJECTS>"]
}
```

Replace revision zero with the observed revision. Snapshot entries are JSON
objects returned by the inspector, not the illustrative string above. Include
the `.codex` and `.claude` installations of every configured local account and
any other explicitly managed roots. Preserve unrelated runtime entries. The
plan checks direct old-source links; it does not allow divergent files or
invent account installations. Review the actual physical move and pointers:

```sh
sudo "$DC2_TOOLING" install source-handoff-plan \
  --candidate-manifest "$DC2_MANIFEST" --source-handoff "$DC2_HANDOFF"
```

This plan is read-only. Registry revisions and all consumer/native checks run
again against the frozen private candidate authority during activation.

## Activate the source handoff

Have source users finish their work and move shells, agents, editors and build
processes outside affected checkouts before the installation window. A stopped
test is not proof that an editor or language server released common Git state.
The installer must run from outside those checkouts as well. Its ordinary
admission drain and complete native inspection stay mandatory.

```sh
sudo "$DC2_TOOLING" install activate \
  --candidate-manifest "$DC2_MANIFEST" \
  --candidate-acceptance "$DC2_ACCEPTANCE" \
  --transaction-dir "$DC2_MOVE_TX" \
  --source-handoff "$DC2_HANDOFF" --yes
```

The same immutable executable hashes and candidate acceptance can be reused;
the candidate manifest still names the old source before this command. The
installed manifest is rebound to `$DC2_NEW` only after verified physical rename,
Git repair and candidate registry commit. The second activation's captured prior
manifest and rollback binaries already point to the external bundle. A failure
before admission restores source and pointers to the old root and selects the
untouched original authority. After admission, the active installation uses the
new source, permanent IDs, external executable links and direct new-root agent
links. `DEVCOORDINATOR2_SOURCE_ROOT` preserves the online and cleanup protections
for that new canonical root.

Verify the actual service fragments, installed manifest, CLI/tooling links,
all selected skill/policy links, linked Git checkouts, stable project/repository
and worktree IDs, storage accounting, old-path absence, daemon/edge source
identity, live routes, history and persistent clients. Capture a separate fresh
live acceptance after the second activation and finalize it:

```sh
sudo "$DC2_TOOLING" install finalize \
  --transaction-dir "$DC2_MOVE_TX" \
  --live-acceptance '<PRIVATE_SECOND_LIVE_ACCEPTANCE_JSON>' --yes
```

For an interrupted current transaction use the exact supported recovery command:

```sh
sudo "$DC2_TOOLING" install recover \
  --transaction-dir '<EXACT_INTERRUPTED_FIRST_OR_SECOND_TRANSACTION>' --yes
```

Do not select an older committed transaction to restore old source or data.
Recovery checks the current installation, authority, source identity and journal;
after admission it completes that installation rather than discarding writes.

## Historical release files and remaining prerequisites

These commands relocate the **active executable base**, not every historical
file under `target/coordinator-releases`. A normal source rename preserves the
remaining old output files with the source; it does not delete them or silently
turn them into a second source archive. Account those exact historical artifacts
and migrate or retire them through the reviewed storage/source workflow after
their recovery obligations are cleared. Their old manifest paths remain
historical evidence; the current first/second recovery paths use the external
bundle. If every historical executable path must itself remain callable, that
is an additional compatibility requirement and is not supplied by this handoff.

The operation remains unavailable until release qualification, installation-slot
ownership, private acceptance/request files, declared destination membership,
edge parent traversal, complete snapshot/agent-pointer inventory and actual
source-user quiescence are established. Preserve another owner's active work;
the native process guard does not authorize terminating it.
