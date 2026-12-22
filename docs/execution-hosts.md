# Running work on a selected server

A Coordinator knows its own explicitly registered SSH destinations. Each
destination has one resident worker and one queue. To share a machine, give
the authorized origins SSH access to the **same worker account** on it.
Different accounts have separate homes and queues. There is no central
directory, automatic enrollment, transitive access or forwarding via a peer.
Use the normal local test workflow when a job belongs here.

## Connect a machine

1. Build the worker at the release revision for the destination OS and CPU.
   The worker package builds independently of the daemon. A native build uses
   `cargo build --locked --release -p devcoordinator2-worker`. Set
   `DEVCOORDINATOR2_SOURCE_COMMIT` to the clean release commit when building.
   Transfer the binary and the corresponding installer under
   [deploy/worker](../deploy/worker). Check the SHA-256 against the build.
2. Run as the intended SSH account. Linux uses a systemd user service and
   macOS uses a LaunchAgent in the logged-in GUI session. On Linux, check
   the account's existing login persistence if it must remain available after
   logout. Windows uses an interactive, limited scheduled task at sign-in.
   Desktop sessions, battery state, OS prompts and installed software can
   affect availability. The installers do not obtain new privileges.
3. On Linux or macOS run `sh install.sh ./devcoordinator2-worker SHA256`.
   Append `--coordinator` on a Linux host running its own Coordinator. Use
   the local installation's execution account and verify that
   `/usr/local/bin/devcoordinator2` points to its CLI. On Windows run
   `./install.ps1 -Candidate ./devcoordinator2-worker.exe -Sha256 SHA256`.
   The resident and the SSH command must see the same home and
   `.devcoordinator2/worker-data`. Keep that directory private.
4. Configure SSH on each origin under the connecting account. Pre-establish
   the host key and configure unattended authentication. The optional
   `~/.devcoordinator2/ssh_config` replaces the default SSH client config
   for these connections. Include the normal user config there if needed.
   The worker exposes no additional network listener. The SSH session runs
   `.devcoordinator2/worker rpc` or `.devcoordinator2\worker.exe rpc`.
   Keep the non-interactive shell's standard output free of startup banners.
5. In **Servers**, use **Add server** or **Browse Tailscale**. Review the
   target before adding it. Browsing reads the local Tailscale client's
   inventory on demand. A name or Tailscale connection alone grants no SSH
   access. Agents can use `execution.configure` with
   `{"action":"add","name":"build","target":"build-alias"}`. Use a short
   server name made of letters, numbers, dots, underscores or dashes.
   The first successful handshake pins a worker identity. A replacement
   cannot take over a queue by reusing the alias.

Check the CPU, RAM, free disk and connection state. A disconnected machine
keeps its last report. A requested pause takes effect at the destination on
reconnection. Pausing an online machine applies across its connected origins.
It preserves local work, accepted reservations and running jobs.
A Coordinator advertises only local project names. Its projects cannot be
managed through another installation's **Servers** page.

### Put remote work on a dedicated disk

Mount the job filesystem at the destination account's
`~/.devcoordinator2/worker-data`. Keep the worker executable and login
definition on the system disk. Both the resident and the SSH client use
the same mount. It holds the queue, incoming files, workspaces, disposable
profiles, results and the recovery records for existing tickets.

Pause new work, wait for the queue to empty and collect all outstanding
results before moving a store. Check for active transport claims and stop
only the idle resident. Preserve the entire private directory, including
`config.json`, history and release receipts. Copy it with permissions intact,
compare it before switching and retain a rollback copy. Never initialize
an empty store for an existing identity. Make the underlying empty mount
point unwritable so an absent disk leaves the worker offline. Confirm the
same worker ID, queue, disk size and free space in `execution.list` before
reopening admission. Eject a removable disk only after draining and
stopping the worker and unmounting its job filesystem.

On macOS, use a private APFS volume with ownership enabled. For removable
media that cannot preserve Unix permissions and links, a growing APFS
sparse bundle can keep the existing disk format. Leave room on the physical
disk for image metadata and other files. The reported capacity is the
mounted filesystem's capacity. Monitor the space on the backing disk too.
See [mounting a macOS worker volume](../deploy/worker/macos-volume.md)
for the login and reconnection helper.

Ordinary jobs always use a private temporary directory. To give native jobs
the same placement, create a regular `job-temp` file in the mounted
`worker-data` directory as the worker owner. Its exact contents are
`per-job` followed by one line feed. Use mode `0600` on Unix and a single
link. When enabled, the worker sets `TMPDIR`, `TEMP` and `TMP` to the job's
own `tmp` directory and keeps the native profile. A malformed setting
prevents native launch. An absent setting preserves the normal native
environment. Applications that explicitly select other paths, including
their own caches, and independent SSH scripts control those paths themselves.

## Submit work

Read `devcoordinator2 call execution.list`. Its top-level `contract` describes
`demand`, `runtime`, `reservation` and `outputs` once for all destinations.
First check `online`, `paused` and `health.accepting`. Compare `health.os`,
`health.arch`, `health.metrics`, `health.devices` and `health.queue`. The
queue includes reservations and explains waits in each item's `reason`.
Choose a compatible reachable machine using the user's directions and
installed programs. A Coordinator never moves work to another machine on its own.
Direct destinations are independent of the legacy wrapper policy described
in [Remote test coordination](instance-configuration.md#remote-test-coordination).
Remote compilation does not occupy a local test slot.
Workers advertising `health.transport_claims=true` also schedule approved
[pinned SSH transports](instance-configuration.md#pinned-transports) on the
same queue. They keep the controller's own data and result protocol.
For an exclusive test whose original wrapper must reconnect, check
`health.verified_transport_return=true` as well. Choose
[verified transport return](#verified-transport-return) when the controller
and wrapper both implement that protocol.

Submit from the account registered for both the checkout and connection.
Pass a JSON object to `devcoordinator2 call execution.submit --params-file -`.
For a build whose sources are tracked, an example request is

```json
{
  "host": "build",
  "repository_id": "REPLACE_WITH_REGISTERED_ID",
  "path": "/absolute/registered/checkout",
  "title": "Release tests",
  "command": ["cargo", "test", "--locked", "--release"],
  "demand": {"cores": 4, "memory_mb": 2048, "disk_mb": 8192},
  "idempotency_key": "release-tests-001"
}
```

- The command is an argument vector. Use an explicit interpreter only when
  needed. Never put tokens or credentials in commands, inputs, outputs or
  queue titles. Titles, project labels and estimates are visible to other
  authorized origins.
- The snapshot contains the present tracked files, including current edits.
  Supply `inputs` as relative file names to replace that list. Check the
  chosen files before submitting. Links, special files, traversal, Git
  metadata and unsafe archive entries fail closed. Use portable paths.
- Ordinary jobs get a disposable work directory, home, cache and temporary
  directory. Set `native: true` when software requires the destination user's
  real profile. Both profiles have the account's OS access. Neither protects
  against untrusted code. A native application may leave files outside the
  job directory, which the worker does not delete. Both modes start in
  the job's `work` directory. A native run does not enter an existing case,
  acquire a supervisor lease, set solver limits or attach to a desktop.
  Keep using registered dispatch when a program requires that supervision.
- Both modes run a batch command with closed standard input and separate
  stdout and stderr logs. The worker provides neither a live bidirectional
  pipe nor reverse loopback forwarding. Keep an approved interactive
  browser controller on its existing transport when it needs these features.
- Specify relative `outputs` for recursive collection and `output_files`
  for required regular files. Choose the scope before starting. The result also
  contains `stdout.log`, `stderr.log` and `result.json`. Commands that fail
  still produce evidence. Retrying the same key returns the existing job
  without taking a different snapshot. Use a new key for a new run.
- For a reservation, specify `reservation_seconds` from 1 to 3600.
  Once status reaches `reserved`, call `execution.commit` with `{"id":"JOB_ID"}`
  before expiry. The interval starts at admission. An expired reservation
  returns a failure result without launching the command.

## Capacity and devices

Every decision leaves current jobs running. Eligible local work goes first.
If no local job fits, a remote job can use spare resources. Jobs waiting for
a device, more memory or more cores do not block smaller eligible jobs.
The scheduler uses supplied estimates, otherwise the worker's measurements
for the same project and command. Reservations and simultaneous starts
consume estimated capacity. After 15 seconds the worker can admit more work
using measured CPU and memory. Sustained CPU usage at or above 98% for
180 seconds blocks additional starts. A shorter spike alone does not.
Memory, disk, device conflicts, an explicit administrative maximum or a
local Coordinator's pressure controls can still delay admission.

Use `demand.quiet: true` for an exclusive measurement requiring 30 seconds
at or below 5% CPU with no active jobs. External programs can still affect
a measurement. Use `demand.exclusive` for named resources. To expose
attached devices, maintain a JSON array of ready device labels in
`~/.devcoordinator2/worker-data/devices.json` on the worker. A request
such as `{"exclusive":["device:phone-1"]}` waits until that label is
available and locks it for the job. The host command drives the device using
the installed platform tools. No mobile daemon or automatic device scan
is involved.

For example, to serialize GPU measurements on a single destination, use
`"demand":{"exclusive":["gpu"],"quiet":true}`. Every participant must
ask that worker for the same key. The key `gpu` requires no advertisement.
`device:gpu` is a separate key and requires `gpu` in `health.devices`.
An empty device list means no labels were advertised. It says nothing about
the physical graphics card. Check its identity and utilization separately.
External SSH commands, old wrappers and supervisors do not automatically
share these locks. Continue using their common lock if they need exclusion.
Read `execution.list` for current capacity, advertised devices, reservations
and guarantees before deciding where to submit.

## Verified transport return

Use this protocol when a graphics measurement must keep its original ticket
from the wrapper's preflight until verified return and cleanup. Request
`verified_return=true` in the [pinned transport declaration](instance-configuration.md#pinned-transports).
Use the same exclusive key on all participating programs and include
`demand.quiet=true` when needed. The worker's normal scheduler still decides
admission. It holds that demand on the original running entry during
collection, disconnection and recovery.

The approved controller and destination wrapper provide the actual program,
result transfer, product checks and cleanup. They must use the same registered
SSH destination and account. This option adds no forwarding, graphics access
or remote command launcher. It does not change `execution.submit`, upgrade
an existing wrapper or check physical GPU utilization. If either peer lacks
support, keep the current reviewed procedure and its safeguards.

### Controller and wrapper protocol

The broker reserves and activates one ticket. The executor gives the pinned
controller `DEVCOORDINATOR_TRANSPORT_ID` and a private
`DEVCOORDINATOR_TRANSPORT_GRANT` JSON object with `id`, `origin`, `worker_id`,
`controller_key` and `wrapper_key`. The ID must match. Before preflight,
save the grant durably in the controller's private recovery storage outside
the repository and evidence directories. Pass only the wrapper key and
identifiers to the reviewed wrapper over the authenticated connection.
Remove the grant from child environments. Never put keys in command lines,
logs, reports, ordinary queue data or prompts.

Use the destination's existing `worker rpc` channel. Recheck the worker ID
and both capabilities on every connection. Send newline-delimited JSON
through private standard input. Each request uses `op="ticket"`, the
original `id`, `origin` and `worker_id`, the sender's private `key` and a
`step` object. For example, an inspection uses `"step":{"action":"inspect"}`.
Require a successful response before proceeding.

1. The wrapper sends `preflight`. Confirm that `ticket` identifies the
   expected project, check and demand. Only this authenticated response's
   `health.queue` omits the ticket itself. Other work remains visible.
   The wrapper must still check its own quiet, device and host conditions.
   Waiting, reserved and activated tickets without preflight can expire
   after 120 seconds without refresh. Once preflight succeeds, the hold has
   no timeout.
2. The wrapper sends `take` with the exact `demand` inside `step`. Launch
   once only when the reply contains `launch=true`. The worker commits
   this decision before replying. A duplicate request or lost reply never
   authorizes another launch. Keep the wrapper's own durable supervisor
   identity linked to this ticket.
3. Keep **all** remote work, return data and temporary files under
   `worker-data/<id>/` beneath the worker root. Start with an absent
   directory. Write the final result as the regular file `result`, bundling
   evidence as needed. For success and failure alike the wrapper sends
   `result` with its independently computed lowercase `sha256`, `bytes` and
   integer `exit_code`. These fields become immutable.
4. The controller collects the original result, verifies the product checks
   and size, saves it durably and hashes the local bytes. Compare that digest
   with `result_sha256` before sending `received` with the local `sha256`.
   The worker checks the file type and length and compares the two peers'
   digest reports. It relies on the approved programs to hash the bytes.
   A missing file, failed check or truncated transfer keeps the claim.
5. After confirming `received`, the wrapper stops all remaining work, removes
   its ticket directory and sends `cleaned` with the same `sha256`. The
   controller sends `release` or lets a successful exit ask the broker to
   do so. The worker independently checks that the directory is absent.
   An empty directory, dangling link or unreadable path keeps the hold.
   Files elsewhere are outside this guarantee. Use the existing reviewed
   procedure if any required remote paths cannot fit inside this directory.

### Reconnect to the original ticket

Use the saved grant with `inspect`. Read `phase`, `ticket`, `result_sha256`,
`result_bytes` and `exit_code` where present. Resume the next unfinished
step on the same connection target. At `claimed`, first find the original
supervisor or its evidence. Never retry by running the command again.
At `result`, resume collecting the existing bytes. At `received`, complete
cleanup. At `cleaned`, recheck and request release. Exact repeated receipts,
cleanup acknowledgements and release requests are safe across worker restarts.
Preserve the local evidence and the original failure status after release.
A controller may send `cancel_unstarted` only before handoff with an absent
workspace. Missing credentials or ambiguous execution require recovery of
the original controller's private state. A queue ID alone cannot release
an active verified ticket.

## Recover a transport claim

The following steps apply to ordinary pinned transports. For verified
return use [the saved grant](#reconnect-to-the-original-ticket) instead.

Look in the destination's `health.queue` for the `transport-` ID, originating
worker ID, project, check and requested resources. A transport has no direct
worker job or result bundle. Before activation an abandoned waiting or
reserved claim expires after 120 seconds without a refresh. Once activated,
the claim survives a dropped SSH connection, executor failure and worker
restart. A successful controller exit confirms verified return and cleanup
to the broker, which releases the claim and waits for acknowledgement.

If the controller fails, preserve its original ticket and connection.
Confirm the controller is stopped and no work remains active. Recover and
verify all required results with the existing controller's recovery
procedure. Check its cleanup independently. Never launch a replacement job
or queue a competing collection against the held lock. If recovery is
incomplete, leave the claim in place.

After recovery, the authorized SSH account can release the exact claim
through the same resident worker. Verify the destination worker identity in
`execution.list` and with `{"op":"health"}` in the same `worker rpc` session.
Use the destination's installed `.devcoordinator2/worker rpc` command
(`.devcoordinator2\worker.exe rpc` on Windows). Send one JSON line with the
original values from the queue, replacing both example identifiers.

```json
{"op":"release_transport","id":"transport-0123456789abcdef0123456789abcdef","origin":"original-worker-id"}
```

Expect `phase` equal to `released` and confirm absence on the next fresh
health sample. Retrying that release is safe if its reply was lost.

## Recover and collect

Read `execution.status` with the job ID. Upload, queue, reservation, running,
collection and release are durable. The origin retries interrupted retrieval
without a retry limit. A verified result at the origin must precede the
acknowledgement which frees worker storage. A lost acknowledgement can be
repeated. Small hashed release receipts and resource measurements survive
cleanup to prevent replay and improve scheduling.

Use `devcoordinator2 execution-download JOB_ID --destination result.tar.gz`
to write a new checksum-verified file. The equivalent protocol operation
`execution.result` supplies bounded base64 chunks by offset. Inspect
`exit_code` and `result.json` before claiming the test succeeded.
`released` describes storage cleanup. The origin retains its private result.

A missing executable produces `spawn_failed` before the command starts.
A worker that loses process tracking after launch still waits for the
command and collects safe files. Check `started_at`, `exit_code` and
`failure` in `result.json`. For example, `process_metadata_failed` can
accompany exit code 0 and a complete output. The origin must still verify
the downloaded files before it can acknowledge the result.

An older `launch_failed` report with no start time can mean the command
already ran. The origin holds that workspace for explicit recovery, even
for a job that requested logs alone. Check what ran before retrying to
avoid doing the same work twice.

If `execution.status` shows `outputs_incomplete`, automatic cleanup has
stopped. Use `execution-download` to retrieve the verified partial bundle.
Inspect `result.json` and `outputs/`. Updated workers include safe siblings
and list affected declarations in `incomplete_outputs`. Older workers can
return only logs and the report. Recover remaining necessary files via
authorized SSH before discarding anything. Once recovery is complete, the
submitting account can call `execution.release` with the job's `id` and
exact `result_sha256`. That authorizes deletion of the remaining workspace.
The origin rechecks its durable local copy before acknowledgement.

**Choose how the origin checks each result before submitting.** Check
`execution.list` for the controller's `contract.outputs` and the selected
host's `health.exact_output_files`. For example, add these fields to the
submission to require a specific picture, collect the rest of the evidence
tree and inspect the bundle before cleanup.

```json
{
  "outputs": ["evidence"],
  "output_files": ["evidence/picture.png", "summary.json"],
  "hold_for_review": true
}
```

Each `outputs` entry accepts a regular file or a tree with at least one file.
A file named `evidence/picture.png/child` can satisfy a recursive request for
`evidence/picture.png`. It cannot satisfy `output_files`. Each exact path must
be unique and relative. It may sit below a recursive declaration. Do not list
the same path in both fields or request anything below an exact file. The
worker collects safe siblings even when a required file is missing, linked
or a directory. A job that never launched cannot supply an exact output,
even if a staged input has the same name. The origin checks the regular files
against the saved request before acknowledging. It holds ambiguous bundles, including
duplicate entries or a file with children, for recovery.

An exact submission needs a worker advertising `exact_output_files: true`.
If that capability is absent at submission, upgrade the worker and retry
the same request. If the destination changes after submission, the existing
job waits for a compatible worker and continues automatically. Do not submit a
second job. A controller supporting `hold_for_review` can keep an ordinary
recursive result from an older worker for manual inspection. Choose this
only when collecting the entire tree is authorized. Otherwise use an approved
transfer that verifies the exact file.

Normally the origin acknowledges a complete result automatically.
`hold_for_review` keeps a complete result in `review_pending` across restarts.
Download the archive, check its contents, then use `execution.release` with
the job's `id` and verified `result_sha256` when authorized. Missing evidence
still takes precedence as `outputs_incomplete`. Both states preserve the
workspace. The origin must have a durable copy matching the digest even
after manual release. If the copy was lost, it retrieves the same bundle
again before acknowledging. Follow the original job until `released`.

Upgrade each submitting controller first. It decides when to acknowledge a
download. An older controller can release a result with an unknown start
time when the archive covers the requested paths, even after the destination
worker has been upgraded.

The worker keeps a hashed job identity, request hash and result digest
after release so that retrying a lost acknowledgement is safe. It can
also retain resource measurements. This route cannot certify zero per-job
residue. Keep a separately reviewed transport for tests requiring proof
that every record has been erased.

If an origin cannot reconnect, restore SSH access to the original worker
and its data directory. Leave unacknowledged files in place. Removing a
registration is blocked while its jobs or collections remain open. Before
upgrading a worker, pause incoming work and allow active jobs to finish.
Stop its user service, run the installer, verify its version and queue,
and resume admission. Do not remove the worker identity during upgrades.
