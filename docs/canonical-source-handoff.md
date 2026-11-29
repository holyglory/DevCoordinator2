# Moving the installed source checkout

The installed Coordinator source moves only through the offline installer.
The ordinary `project.checkout.relocate.*` API continues to refuse its configured
canonical root, including after that root has moved. The installer keeps the
same clean `main`, fetched `origin/main`, Git repository and checkout identities.
This follows the owner-confirmed shared-checkout, non-root repository execution,
edge read-only source, and coordinated project-migration assumptions in
`security-assumptions.md`; it adds no online relocation exception.

Prepare and qualify the merged candidate through the normal non-self-hosting
release process. Build it outside source with `install build --build-root` in
the project's declared build root. Both the installed release and candidate
must already use stable executable paths outside the old and new source
directories. If the installed release still executes from inside source, first
perform a normal qualified activation at the old source root using the stable
build root. This prevents a rename from making the running executable, CLI,
installer or its rollback binaries disappear.

Record a private root-owned mode-0600 handoff request. It has schema 1,
`expected_installed_manifest_sha256`, the exact ordinary relocation `Prepare`
object in `relocation`, explicit `skill_roots`, explicit `policy_targets`, and
`installer_snapshots`. Snapshot entries are the installer's verified
`PinnedSource` records, not arbitrary Git worktrees. Include every retained
installation-owned source snapshot; the current activation's rollback snapshot
is included automatically. Unregistered ordinary linked checkouts must be
registered before the handoff. The destination must be inside every owning
project's declared source roots. A legacy installed source outside those roots
is accepted only through this exact installer request.

Pass this request to the normal `install activate --source-handoff REQUEST`
alongside its candidate manifest, complete candidate acceptance and a fresh
private cutover transaction. The handoff requires the current PostgreSQL
authority and a same-filesystem rename. It does not copy or remove source trees.
The installer closes admission, waits for accepted work, stops and guards the
daemon and edge, verifies the native backup, and creates its separate candidate
authority before moving anything. It holds the daemon endpoint lock during
the move and uses the existing relocation domain to update candidate registry,
project and storage records while preserving their permanent IDs.

The source is renamed and its complete linked Git membership repaired. The
installer checks clean main and physical identities again, updates only the
reviewed direct agent pointers through their transaction managers, and binds
the service and manifest to the new source root. The instance setting
`DEVCOORDINATOR2_SOURCE_ROOT` carries the canonical-source guard into the new
daemon. CLI and executable paths retain the exact verified release binaries.

A failure before write admission restores the exact source directory and agent
pointers and selects the untouched original authority. `install recover` reads
the handoff journal from that same transaction and can recover an interrupted
move. After admission, recovery preserves the new authority and its writes; it
must finish the committed installation rather than reverse the source or
restore an older database. Keep failed transaction evidence intact.

Coordinate the installation slot and keep canonical source fixed throughout the
drain. Active builds, shells, agent processes or other consumers using the
source, a linked checkout or shared Git metadata must finish or explicitly move
away before the handoff. The native process and mount scan remains mandatory;
incomplete inspection is a refusal. Running deployments or unresolved recorded
consumers also remain prerequisites under the ordinary relocation rules.
The existing edge account must be able to traverse the exact destination
parents; prepare that source access through the reviewed installer setup.
Neither this operation nor its tests stop another owner's session, discard
dirty work, remove credentials, or bypass an active-work refusal.
Invoke the installer from a stable directory outside the source and all linked
checkouts, so its waiting shell does not itself keep a checkout active. Other
agents and editors must release their own source processes; an installer request
does not authorize killing them.

The opt-in installer rehearsal `run --canonical-source-handoff` runs against a
new marker-owned fixture root with private systemd, edge, PostgreSQL and source
copies. With a current normal four-binary prior it bootstraps a new empty native
authority. With the historical native prior bundle it retains the complete
ordinary/native upgrade scenarios. It verifies a failed handoff returning to
the original folder and a successful handoff preserving identities, links,
service health and accepted history. Its fixture input evidence is invalid for
ordinary installation acceptance.
Keep executable artifacts and their immutable Git object source outside `/tmp`
and `/var/tmp`: the fixture services deliberately use private temporary
namespaces. Reports may still be retained at the explicit `/var/tmp` report path.
