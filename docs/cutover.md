# PostgreSQL/v3 activation and recovery

## Current PostgreSQL/v3 activation

The authority migration happens once, after isolated full-source and migration
rehearsals. Build and verify the four stamped binaries: `devcoordinator2`,
`devcoordinator2-tooling`, `devcoordinator2-executor`, and
`devcoordinator2-migrate-authority`. Keep binaries, PostgreSQL configuration,
backups and raw evidence outside source. The complete release contract is
[acceptance-v3.md](acceptance-v3.md).

Leave `--transaction-dir` unset for a new activation under
`/var/lib/devcoordinator2/cutover/`. If you choose a path, use a fresh directory
under that parent, under `/var/lib/devcoordinator2/install-transactions/`, or
in a private location outside the state directory. A new arbitrary name
directly under `/var/lib/devcoordinator2/` would prevent safe state setup.

To check an explicit path before activation, pass that same path to preflight.

```sh
sudo devcoordinator2-tooling install preflight --source-root "$source_root" \
  --transaction-dir "$transaction"
```

With this option, `transaction_directory_checked` confirms that the proposed
path and existing state entries passed inspection. This check creates no
directories and changes no permissions or ownership. Without the option,
preflight checks only the checkout. Activation repeats the state check before
draining work. If it finds an unrecognized entry, preserve it and verify its
origin before retrying. Choosing another path alone cannot resolve an
unrecognized entry left by an earlier attempt.

### Plan around accepted work

Before announcing a maintenance window, inspect the installed version, the
proposed release and the tests still running. Use the reviewed tooling binary
and repeat this read immediately before changing the shared checkout.
Omit `--candidate-manifest` if the new binaries have yet to be built.

```sh
sudo devcoordinator2-tooling install maintenance-status \
  --candidate-manifest "$candidate_manifest"
```

The report leaves test admission and all leases unchanged. It shows the
current test count and up to 100 run IDs. Check `active_ids_complete` before
relying on the list. A missing count means activity is unknown. A run's
deadline is a ceiling. The activity receipt does not predict when it will
finish. Check the named runs, active storage scans and pending feedback
deliveries with their owners. Keep preparing independent work while starts
are open. Tell owners when admission may close, which work will continue,
the likely interruption and what remains uncertain. Give the Telegram agent
the decision about sending a notification. The installer sends no messages.

### How the installation agent learns about maintenance

The daemon gives the persistent Telegram agent a private review of
activation conflicts (`installer.conflict`) and changes to the maintenance
window (`installer.maintenance`). An active agent can read and acknowledge
them in its inbox. An idle agent receives the pending review automatically.
Standard filters and server subscriptions apply. Only the agent's explicit
decision can send a subscriber notice. Silence, a timeout and a service
restart never authorize a send. Running `install maintenance-status` or
reviewing a plan does not create a review.

Each observation describes what the installer verified **at that time**.
The process ID identifies the operation at the observation time. It does
not identify a person or prove that the process is still running. Unknown
values stay empty. Recheck the current status before acting, especially
after a failed switch, interruption or recovery.

Both sides must support this handoff. New tooling writes the latest 16
observations of each kind into two private files in the installation's
runtime directory. Identical retries within a minute can share one entry.
A supporting daemon reads them on its Telegram delivery worker, even after
a daemon restart in the same boot. It saves the cursor and the pending
review together. An older daemon cannot review the files during the first
upgrade. A new daemon can pick up that upgrade's retained observations
after activation. Older tooling produces no reviews. No events are inferred
from an old status file or a previous boot. Reviews already saved in the
database survive a reboot.

Reporting is best effort. A missing, unsafe or unavailable report cannot
block the installer, reopen admission or change the result of a command.
Keep following the original transaction and check pending deliveries.

### Choose the admission window

The following example allows up to 15 minutes for an idle opportunity.

```sh
sudo devcoordinator2-tooling install activate \
  --candidate-manifest "$candidate_manifest" \
  --candidate-acceptance "$candidate_acceptance" \
  --wait-for-idle-seconds 900 --max-drain-seconds 60 --yes
```

* With `--wait-for-idle-seconds`, other projects can start work while the
  installer observes activity. Zero requests an immediate idle check.
  The installer rechecks the count under the same lock used by starts.
  If a start wins the race or the wait expires with work active, activation
  is postponed. It never fences the endpoint or stops either service.
* On a continuously busy host, omit the idle wait and specify
  `--max-drain-seconds` for the announced period in which new starts may
  pause while accepted work finishes. If work remains at that limit, the
  installer releases its own admission lease before returning failure.
  Accepted jobs and their cleanup continue on the previous release.
  Neither option interrupts an accepted job or imposes a timeout on the
  subsequent backup, migration, verification or recovery.
* Without either option, activation retains its existing behavior. It
  closes admission after preparation and waits for every accepted test.

Follow the original installer using the same read-only report. During a
bounded wait, `wait_deadline_at_ms` is the current deadline. Times use UTC
Unix milliseconds. The report separates open preparation, the closed drain
and the switch after quiescence. `estimated_switch_ms` uses the last verified
switch observed since boot, including checks before reopening. It cannot
predict the duration of a particular HTTP interruption. A missing estimate
means no measurement is available. If the estimate is exceeded, report the
delay and keep following the original transaction. After a successful
switch, check the installed version, reopening time, endpoint, ordinary
admission and the original pending requests. Reopening alone cannot show
which callers reconnected or whether a particular delivery succeeded.

If another operation owns the window, preserve its checkout, leases and
transaction. The report identifies the operation, verified process ID,
release commits and a transaction path digest when available. It never
infers a person from a process ID. Wait for the original result, then
recheck the report and the running edge. An interrupted or unverified
transaction needs inspection with its original private evidence. Use the
recovery procedure below if applicable. Never delete its marker or begin
a competing installation. After postponement, retain any created transaction
and choose a fresh transaction directory for a new attempt.

### Activate a qualified candidate

`install activate --candidate-manifest FILE --candidate-acceptance FILE --yes`
requires a root-owned mode-0600 acceptance receipt tied to the exact source
commit, all four binary hashes and completed workspace, skills, root acceptance,
migration, restart, critical API and functional checks. It drains accepted work,
fences the endpoint, stops old writers, creates the verified frozen SQLite
backup, imports the native PostgreSQL schema, restarts PostgreSQL and compares
the full import before candidate startup. The dedicated PostgreSQL 17 service
runs as `devcoordinator2-pg`, with a private Unix socket and no TCP listener.
The daemon reads a root-owned mode-0600 connection file.

On cold boot the daemon waits for PostgreSQL to signal readiness to systemd.
The [PostgreSQL 17 build needs systemd support](https://www.postgresql.org/docs/17/server-start.html)
for this signal. The database has ten minutes to start and complete recovery.
The gateway can start independently and has five minutes to load its routes,
bind the listeners and signal readiness. These [service start deadlines](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#TimeoutStartSec=)
leave the installer's checks and the shutdown timeouts unchanged. Check
`NRestarts` for all three units when investigating a slow boot. A service
can be active after an earlier attempt failed.

While the fence remains, the candidate accepts read operations using exact
identities; path-based reads that could register a repository are refused.
Periodic maintenance, external delivery and deferred recovery wait for commit.
One controlled initial health observation supports candidate health checks.
For a fresh authority with no route records, document, generation floor or
generation metadata, controlled startup also publishes its first empty route
projection through the normal publisher. This creates one derived generation
for the edge to acknowledge before admission. Existing projections and route
authority remain unchanged by this initialization; the route verifier still
requires the matching real edge acknowledgement.
Keep the Console on its matching source during the freeze: changing the canonical
checkout must never serve v3 JavaScript through the old live edge protocol.

Before draining an installed release, activation verifies its prior binary
manifest and retains a clean detached linked checkout of that exact commit under
`/var/lib/devcoordinator2-sources/`. The edge script and Console files are checked
against their Git object hashes; the canonical checkout stays on clean current
`main`. The transaction retains this source binding. A rollback selects that
prior edge script and Console directory, preserves private environment values,
and stamps the prior commit rather than the newer canonical commit.

If an older interrupted rollback already left the old daemon paired with the
newer edge source, repair only that source binding with the reviewed candidate
tooling binary:

```sh
devcoordinator2-tooling install repair-edge-source \
  --installed-manifest /etc/devcoordinator2/install-manifest.json --yes
```

This verifies the installed release, prepares or verifies its linked source,
grants the existing edge account read access only to the edge and Console trees,
updates the edge's exact source paths, and restarts only the edge. It does not
activate v3, change the daemon or close test admission. Verify the restored
Console/API journey afterward; an active edge alone does not prove that journey.
Missing or changed prior source, binaries or private bindings refuse repair.

A fetch in a linked worktree can advance the shared `origin/main` while the
canonical checkout still serves the installed release. `install location`
then reports the installed, checkout and fetched commits separately, with
`requires_fast_forward` set. This preparation path requires clean `main`
at the verified installed commit and a proven fast-forward to the fetched
commit. An unrelated history, dirty source or unverified release stops it.
Run the same edge-only repair **before** advancing the canonical checkout,
even if the new gateway and Console files appear identical. Check the
actual running Node script, `EDGE_CONSOLE_DIR`, source revision, served
assets and both allowed and denied test URL requests. Recheck installation
ownership, then fast-forward only to the reviewed commit. Run strict
preflight again. Building, activating and starting the daemon still require
clean current `main` matching fetched `origin/main`.

If switching to the pin fails, the installer can restore the old binding
only while its gateway and Console still match the installed release.
It refuses to reselect a canonical checkout that now contains different
files. After any failed repair, check the actual serving process and URLs
before continuing.

The installed HTTPS renewal hook can use that exact verified detached source.
It checks the installed binaries, retained files, service unit, Console path
and revision. A failed renewal restores the prior certificate and key using
the existing private recovery procedure. After the switch verify the new
served certificate and access behavior and retain failure evidence.

## Keep test URLs available during a PostgreSQL upgrade

Before advancing the canonical checkout, use the source repair command above
to pin the running edge to the installed release if it still uses that checkout.
Check an authenticated test URL and the matching Console source revision. An
upgrade to a different commit refuses an unpinned edge. Leave both service
units under the installer's control for the entire transaction.

The installer drains accepted work and fences both services against an
unexpected start. Only the daemon stops for the frozen PostgreSQL backup.
The same edge process keeps serving existing deployments with the last
accepted routes, sessions and grants. Console operations that need the daemon
and changes to routes or grants must wait. The installer checks the unit,
process identity, startup guards and stopped writer between database steps.
During a complete startup guard check, a systemd property read can time out
before returning any data. The installer then looks up the same unit again
and repeats the entire check once. A second timeout, incomplete reply or
changed guard stops the step and triggers normal recovery. This retry never
repeats a standalone lookup before stopping a service, a service change,
a backup or a migration.
If systemd reports that the stop job was cancelled, the installer rechecks the
same guarded unit for a bounded interval and accepts the stop only after the
unit is inactive with `MainPID=0`. An active process, an unconfirmed state or a
different stop error still triggers normal recovery.

During an ordinary upgrade it switches the edge only after the restored
candidate has passed migration, PostgreSQL restart and backup verification.
The final service switch can briefly interrupt requests. A physical canonical
source move stops the edge just before moving its files. SQLite conversion
and rollback continue to stop both services.

### Cancel before migration

The installer owner can request cancellation while a native transaction is
in `freezing`. Use the **exact absolute transaction directory of this running
activation**. Check the snapshot status and the private ticket without
printing their contents. Rename the existing ticket once within that directory.

```sh
transaction=/absolute/current-activation
sudo jq -e '.status == "freezing"' "$transaction/installation-snapshot.json" >/dev/null &&
  sudo test -f "$transaction/cancel-before-migration.available" &&
  sudo mv --no-clobber --no-target-directory -- \
    "$transaction/cancel-before-migration.available" \
    "$transaction/cancel-before-migration.requested" &&
  sudo test ! -e "$transaction/cancel-before-migration.available" &&
  sudo test -f "$transaction/cancel-before-migration.requested"
```

The current backup or verification command runs to completion. The installer
then checks for cancellation before proceeding. The owner and installer must
consume the same ticket. If the installer has already renamed it to
`cancel-before-migration.closed`, the request is too late. Do not copy, edit,
recreate or move a ticket from a different transaction. The installer rejects
foreign or duplicate evidence. A successful shell command alone does not prove
recovery.

Wait for the original installer to report cancellation and exit. On successful
recovery, `sudo jq -r .status "$transaction/installation-snapshot.json"` prints
`recovered`. Verify the prior daemon, authenticated URL and Console revision.
The installer rechecks the original configuration, source and PostgreSQL
authority before reopening the prior installation. It never restores the
unverified backup. If the installer exits with recovery still pending, preserve
both guards and use the exact transaction with `install recover` below only
after confirming the original installer is no longer active. Do not signal a
helper, restart either unit manually or start a competing installation.

## Isolated installer rehearsal

The feature-gated `devcoordinator2-install-rehearsal` binary exercises the real
installer and systemd PostgreSQL configuration before live activation. It needs
an explicit candidate and prior binary manifest, a complete
permanent PostgreSQL 17 tool directory, existing non-root test identities, and a
new external root. No installed authority database or live-resource identities
are copied into the fixture.

```sh
devcoordinator2-install-rehearsal run \
  --candidate-manifest /tmp/candidate-manifest.json \
  --prior-manifest /tmp/prior-manifest.json \
  --work-root /var/lib/devcoordinator2-rustint-installer-proof \
  --report /tmp/devcoordinator2-installer-proof.json \
  --postgres-bin /usr/lib/postgresql/17/bin \
  --postgres-account "$fixture_postgres_account" \
  --caller-uid "$fixture_uid" --caller-gid "$fixture_gid"
```

The fixture uses unique runtime-only units and a network-private edge checked
inside its own namespace. For a current PostgreSQL installation, add
`--canonical-source-handoff` to the command above. Use a prior normal v3 release
with all four verified binaries for `--prior-manifest` and omit
`--native-prior-manifest`. Before the separate source move, this mode runs two
ordinary upgrades with a delayed backup verification. A non-root client inside
the fixture's network checks the protected URL, a denied session, anonymous
sign-in and the previous Console revision throughout verification. After the
early cancellation case, the rehearsal simulates losing one real systemd
property reply and requires a fresh observation while the protected URL
continues serving. It then exercises a failed service switch, checks the prior
authority and accepted history, and verifies rollback and successful source
relocation. If activation fails before relocation creates a rollback journal,
the private report gives the earlier activation error.
Request counts and timing are retained with the private rehearsal evidence.

The default mode uses a schema-34/v2 prior. It drains a real accepted run, verifies a real
pre-admission rollback after a deliberate Node startup failure, retries with a
fresh candidate database, records a v3 API write, and checks persistence after
PostgreSQL and daemon restart. It also verifies refusal of installed paths,
foreign aliases, installed units, production use of fixture admission evidence,
and stale SQLite rollback after admission.

Only the owned fixture units and root are retired. Private command, service and
migration evidence remains next to the report. Every report and input proof is
explicitly `fixture_only`; it cannot satisfy the production acceptance-receipt
parser or authorize live activation. Browser, live-source and full candidate
acceptance remain separate obligations.

To rehearse the historical two-stage migration through PostgreSQL, add
`--native-prior-manifest /absolute/verified-normal-v3-manifest.json`. Keep
`--prior-manifest` bound to the historical v2 three-binary bundle. The additional
manifest must name the verified normal release that applies native migration 13;
the candidate must be a later normal v3 release. Neither binary bundle is rebuilt
or modified by the rehearsal.

This mode first runs the same six legacy checks against the prior normal release
to create a real PostgreSQL 13 installation with accepted API history. It then
pins that release's edge source and advances only a marker-owned source clone and
its local bare origin to the candidate commit. Private phase manifests preserve
the original binary paths, source stamps and hashes; their source roots point to
that owned clone. The canonical checkout and installed services remain untouched.

The native phase runs the actual installer, injects the real edge startup failure
after migration, verifies rollback to the original PostgreSQL database and private
bindings, and retries into a fresh candidate database. It checks inherited SQLite
retirement targets, an accepted write after PostgreSQL and daemon restart, and the
specific refusal to roll back an admitted PostgreSQL installation. Both phase
proofs remain sealed, marker-bound and `fixture_only`; production receipt parsing
continues to reject them. Run the ordinary mode and native mode on separate new
roots when verifying both candidate installation paths. Native reports identify
the bootstrap release separately from the final candidate, and cleanup retains
the private bindings and command evidence before removing only the owned clone,
bare origin, database cluster and units.

Activation durably commits the PostgreSQL installation before admitting new
mutations. Its result is `activated_awaiting_final_acceptance`; the old SQLite
source and temporary rollback copy remain protected. A failure before admission
can restore the prior daemon and frozen SQLite state. Once admission opens,
recovery must preserve PostgreSQL writes and cannot restore stale SQLite.

Verify the live v3 browser journeys, edge/source identity, critical journeys and
API results, and reconnection of persistent MCP clients. Replacing the binary
on disk does not update an already-running stdio adapter. Retain that evidence
and create a fresh root-owned mode-0600 live acceptance receipt bound to the
same commit and four binaries, with an observation time after activation.

Only then run:

```sh
devcoordinator2-tooling install finalize \
  --transaction-dir /absolute/activation \
  --live-acceptance /absolute/live-acceptance.json --yes
```

Finalization verifies a fresh PostgreSQL dump through an isolated restore, checks
source identities, and retires only the verified frozen SQLite source and
temporary migration backup. It is idempotent and retains a finalization receipt.
Unrelated databases, repository test state, open bug files and external usage
collectors are never retirement targets. PostgreSQL recovery backups remain.

The following sections describe deployment proofs and historical snapshot inspection;
protocol-v3 calls use `devcoordinator2 call <operation> --params JSON` or a bounded
`--params-file FILE`.

Every step here that changes the live public edge, fences the legacy
system, removes direct Docker access, or imports live state is executed by
the owner, deliberately, with a rollback path. Concrete names (domain,
accounts, legacy unit names, paths) are instance data kept in the untracked
`instance/` directory; this runbook uses placeholders.

## Rust cutover preparation

- `devcoordinator2-tooling install configure` creates or preserves the client
  group, edge account, instance configuration, private source policies,
  direct skill/policy links, and the edge's read-only access to the canonical
  checkout. `--canary` keeps the edge HTTP-only on the selected private port.
- `devcoordinator2-tooling install build` accepts only a clean canonical
  `main` equal to the already-fetched `origin/main`. It builds all four Rust
  executables as the checkout owner, probes their embedded commit, hashes
  them, and writes a root-owned mode-0600 candidate manifest. There is no
  copied release tree.
- `devcoordinator2-tooling install verify` rechecks the candidate manifest,
  embedded commits, hashes, and executable identities. `install plan` shows
  the exact unit and direct-link targets without changing the live service.
- `devcoordinator2-tooling legacy export` can inspect older non-authority stores.
  Keep its export private and outside source; it is separate from the complete
  SQLite authority migration.
- `devcoordinator2-tooling legacy import --dry-run` prints what would be imported and a
  deployment declaration plan; without `--dry-run` it imports
  administrators, Telegram chat links/subscriptions, and open bugs.

## Pre-cutover proofs (handover §20)

### Inspect missing planning records without restoring authority

Use the compiled local tool against one explicitly selected activation directory:

```sh
devcoordinator2-tooling planning inspect-backup \
  --transaction-dir /absolute/saved/activation \
  --repository-id r0000000000000001 \
  --task-id p0000000000000001
```

It verifies the selected private activation snapshot. Historical schema-1/2
`authority-before.sqlite3` archives use immutable read-only SQLite without
migrations or WAL/SHM creation. Schema-3 `authority-before.pgdump` archives are
restored into a uniquely owned temporary PostgreSQL database, inspected read-only,
and removed without touching the configured authority database.
The result contains repository-scoped planning counts and the repository identity
of each explicitly requested task, not private record text or installation
contents. It checks file identity and hashes before and after inspection.
For requested tasks in the selected repository, it also reports the saved
status, update timestamp and list position when those columns are available.
Statuses and timestamps are validated before disclosure; unrelated tasks expose
only their repository identity. These observations do not choose a conflicting
version or authorize a live write.
Optional `--identities` adds up to 4,096 IDs and ordering numbers per planning
family, plus hashes of decision references, for collision analysis. It does not
export titles, outcomes, reference text or private installation values.
Schema-2 snapshots must match their recorded backup hash; schema-1 snapshots
without that historical binding are labelled `legacy_without_recorded_hash`.
The newly calculated hash identifies the inspected bytes but does not establish
their historical authenticity or completeness.

This command does not restore records, change live authority, or make a backup
the current completion ledger. Missing-record recovery requires a separately
reviewed plan that preserves newer authoritative records; do not use whole-state
installation rollback to merge missing planning history.

### Required proofs

1. **Public authentication/grant boundary** — register the console
   redirect URI with the identity provider for the canary origin, fill
   `/etc/devcoordinator2/edge/oidc.client_id|client_secret`, restart the
   edge, sign in as the bootstrap administrator, invite a second identity,
   confirm a granted route works and a revoked one is denied.
2. **One permanent heterogeneous deployment** (worker + PostgreSQL) — add
   `[deployment.*]` declarations (from the import plan) to one repository,
   `devcoordinator2 call deployment.apply --params-file /absolute/apply.json`, verify
   via Console; repeat for a `@worktree` instance if wanted.
3. **Immediate test with Docker/PostgreSQL cleanup** — `[test.<name>.postgres]`
   in that repository; `devcoordinator2 call test.start`, verify the container is
   gone afterwards.
4. **Attribution and health reconciliation** — `devcoordinator2 call health.repositories` / Console Health: managed + DevCoordinator + other = host.
5. **Telegram and bugs** — put the bot token in the file named by
   `DEVCOORDINATOR2_TELEGRAM_TOKEN_FILE` (mode 0600), restart the daemon,
   `/start` the bot, `devcoordinator2 call telegram.link --params-file /absolute/link.json`,
   subscribe, trigger a deployment event; `devcoordinator2 call bug.report --params-file /absolute/bug.json`.

## Recovery and later updates

Use the exact activation receipt to select an interrupted transaction:

```sh
devcoordinator2-tooling install recover \
  --transaction-dir /absolute/interrupted-activation --yes
```

Recovery rejects a missing target, a completed transaction, a mismatched
installation, or changed backup evidence. Before admission it restores the
captured installation and authority binding. After admission it cannot restore
old SQLite or discard newer PostgreSQL writes. Recovery of missing individual
planning records uses the repository-scoped inspection and conflict-review
operations above; it is not a whole-database rollback.

Activation and recovery reconcile stable route leases and live listeners,
publish above the durable route-generation floor, and verify the edge accepted
the publication. A running service alone does not prove API readiness. Idle
observers reconnect from their last cursor after the activation window; accepted
finite operations must finish before the old process stops. Failed draining
reopens admission and preserves the accepted work.

Managed cleanup jobs persist across daemon restarts. On shutdown the worker
pauses before admitting another removal and saves the outcome of an active
step. A native operation or database wait already in progress can still take
time. After the new daemon starts, inspect the same job and its receipts.
Recovery uses its existing authorization and deadlines. Do not start a
second cleanup to resume the first.

Later updates are developed and validated in worktrees, merged to `origin/main`,
and fast-forwarded into the clean canonical checkout. Each activation uses a
new owned PostgreSQL candidate database restored from a verified private backup.
It does not modify the prior authority database in place. Retained SQLite
retirement obligations must be finalized before they can be superseded.

Uninstallation is a separate owner-authorized operation. Select exact service,
configuration and marker-bound state identities; never remove state with a
wildcard. PostgreSQL recovery backups, credentials, unrelated services and user
data are preserved unless their removal is explicitly authorized.
