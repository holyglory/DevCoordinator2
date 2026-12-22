# Instance Configuration

All installation-specific values live outside the committed repository:

- Installed daemon: `/etc/devcoordinator2/instance.env`
  (root-owned, mode 0640, group = the daemon client group).
- Development: an untracked `.env` in the checkout root (gitignored), or
  `DEVCOORDINATOR2_*` environment variables directly.
- Human notes (accounts, legacy paths): the untracked `instance/`
  directory.

Environment variables override file values; file values override defaults.
Format: `KEY=value` lines, `#` comments, no quoting semantics beyond
stripping one pair of surrounding quotes.

## Variables (Phase 1)

| Variable | Default | Meaning |
|---|---|---|
| `DEVCOORDINATOR2_SOCKET` | `/run/devcoordinator2/daemon.sock` | daemon Unix socket path |
| `DEVCOORDINATOR2_SANDBOX_BRIDGE_DIR` | `/tmp/devcoordinator2-bridge` | daemon-owned file transport used only when a client sandbox denies socket syscalls |
| `DEVCOORDINATOR2_STATE_DIR` | `/var/lib/devcoordinator2` | non-database runtime state; PostgreSQL has a separate dedicated data directory |
| `DEVCOORDINATOR2_DATABASE_CONFIG` | `/etc/devcoordinator2/postgres.json` | mode-0600 service-owned JSON containing `{schema:1,connection:"host=/run/devcoordinator2-postgres dbname=devcoordinator2 user=devcoordinator2"}`; only daemon and installer read it |
| `DEVCOORDINATOR2_UNIT_PREFIX` | `devcoordinator2-test` | transient test unit prefix (dev instances use e.g. `devcoordinator2-dev`) |
| `DEVCOORDINATOR2_REMOTE_TEST_CAPACITY_FILE` | (unset) | optional absolute path to the host's private remote coordination policy, supplied only through the daemon process environment |
| `DEVCOORDINATOR2_SLICE` | `devcoordinator2-tests.slice` | parent slice for test units; the installed slice applies `MemoryHigh=70%` and `MemoryMax=80%` to disposable test workloads |
| `DEVCOORDINATOR2_CLIENT_GROUP` | `devcoordinator2-clients` | Unix group granted socket access |
| `DEVCOORDINATOR2_PORT_RANGE` | `20000-29999` | host port range the daemon leases to deployment components |
| `DEVCOORDINATOR2_BASE_DOMAIN` | (empty) | base public domain; deployment `domain` labels resolve beneath it (Phase 3+) |
| `DEVCOORDINATOR2_EDGE_UID` | (unset) | Unix uid of the edge service; the only peer allowed to assert a public identity |
| `DEVCOORDINATOR2_ADMIN_EMAILS` | (empty) | comma-separated bootstrap administrators |
| `DEVCOORDINATOR2_TELEGRAM_TOKEN_FILE` | (unset) | private 0600 file holding the single server-owned bot token; unset disables notifications |
| `DEVCOORDINATOR2_TELEGRAM_API` | `https://api.telegram.org` | API base (tests point it at a fixture) |
| `DEVCOORDINATOR2_BUGS_DIR` | `/var/lib/devcoordinator2-bugs` | independent open-bug store; world-writable so any local account reports bugs (DC2-2026-08-24-OPEN-LOCAL-ACCESS) |
| `DEVCOORDINATOR2_COMPOSE_ENV_ALLOWLIST_FILE` | (unset) | absolute private schema-1 JSON file authorizing exact repository-ID/relative-path Compose interpolation files |
| `DEVCOORDINATOR2_CODEX_USAGE_SOURCES_FILE` | (unset) | absolute root-only schema-1 JSON file listing the same-owner Codex collectors that may contribute combined repository analytics |
| `DEVCOORDINATOR2_AGENT_CAPABILITY_SOURCES_FILE` | (unset) | absolute root-only schema-1 JSON file listing same-owner harness executables used for model and effort discovery |
| `DEVCOORDINATOR2_AGENT_RUNTIME_SOURCES_FILE` | (unset) | absolute root-only schema-1 JSON file binding the Codex, Claude, or Antigravity provider executable and same-owner account used by the persistent Telegram agent; when unset, configured Codex and Antigravity capability sources are reused, followed by the existing private Codex usage-source binding |

Edge configuration lives in `/etc/devcoordinator2/edge.env` (`docs/edge.md`).

The socket's runtime directory also contains three content-free coordination
files. `test-admission.lock` closes the start-versus-upgrade race;
`test-drain.json` is a root-owned live installer lease; and
`test-activity.json` is an atomic receipt containing only active run and unit
identities. A normal source-owned installer waits on receipt replacement
events before restarting services from the verified live checkout. A dead lease is removed on the next start,
and the first upgrade from an older daemon temporarily fences its socket with a
parent-death guard so an interrupted installer restores connectivity. None of
these files is completion evidence for a check, contains a command, output,
path, credential, or caller identity, or changes REQ-TEST-08 crash recovery.

Clients that receive `EPERM` while creating or connecting a socket use the
same protocol-3 request and response envelope through the daemon-owned
`DEVCOORDINATOR2_SANDBOX_BRIDGE_DIR`. The bridge directory is root-owned and
sticky; request and response files are private (`0600`), bounded by the normal
protocol limits, and responses are owned by the request file's UID/GID. The
daemon validates the envelope before dispatch and never treats its client
identity field as authority. The Unix socket remains the first path. The
bridge does not listen on TCP or change operation authorization. Interrupted
processing files produce a bounded re-query error rather than replaying a
mutation.

## Direct execution workers

See [Running work on a selected server](execution-hosts.md) for Linux,
macOS and Windows setup, account ownership, managed queues, idle measurements
and collection. Each installation keeps an independent list of SSH targets.

## Remote test coordination

By default all checks use ordinary local admission. Use this option only
for a reviewed, lightweight wrapper that dispatches work to a known remote
machine or retrieves an existing result. A local build, a command that
can switch to local execution, or a wrapper whose destination can change
without review belongs in the ordinary queue. The coordinator accounts for
capacity. The wrapper still owns remote transport, exact ticket and result
verification, credentials and cleanup. This setting grants no network or data
access and never changes the execution account.

Use ordinary `test.start` for repository scripts that read local build
artifacts, including sealed packets. Keep the dependencies in `consumes`.
A dedicated installed controller that only transfers opaque data may instead
use a [pinned transport](#pinned-transports). A successful preview checks the
declaration. It cannot tell what an external program will actually read.

Review a separate collection step on its own merits. It can qualify when it
only retrieves an existing attempt, verifies the ticket and resumes a partial
download without consuming a local build artifact. If it needs that artifact,
can launch new work or reuses a previous check result, keep it under ordinary
admission. Preserve the original ticket on every recovery attempt.

An SSH registration in **Servers** assigns no numeric wrapper host. Only
the local administrator's reviewed policy can associate a binding with one.
Keep the controller's shared lock whenever other callers use it. Only a
pinned transport joins the direct worker's queue. Existing wrapper approvals
keep their original behavior.

1. Review the wrapper, destination, input handling, dependencies and actual
   local cost under existing development authority. Use the same numeric host
   for every route to the same machine. Choose `execute` for remote work and
   `collect` only for retrieving completed work. Do not use scripts or mutable
   inputs outside the reviewed source to choose a different workload.
2. As the registered non-root user, call
   [`test.capacity.preview`](contract-commands.md#testcapacitypreview)
   with the exact planned start selection and check. Keep its entire response
   `data` object as the binding. A preview checks eligibility, not the
   behavior of the command. Only direct uncached process checks are eligible.
   Keep local builds, discovery, database fixtures, environment-file
   consumers and reused results under ordinary admission. An ordinary
   wrapper approval also excludes consumed artifacts. The binding includes the resolved executable's
   identity. Use an absolute executable or a search path of absolute
   directories. Review and preview again after a tool replacement.
3. Use a private JSON file with `schema` equal to `1` for legacy wrappers
   or `2` for a policy that also supports pinned transports, and `authorizations`
   containing at most 128 objects. Each has exactly `binding` (the complete
   preview data), `host` (an integer from 1 to 32) and `role` (`execute` or
   `collect`). Bindings must have distinct digests. An empty policy is
   `{"schema":1,"authorizations":[]}`. Preserve unrelated approvals. Install
   atomically as a root-owned regular file with mode `0600`, at most 64 KiB,
   under a canonical root-owned directory without group or other writes.
   Keep the file outside the repository. Never put hostnames, commands,
   ticket contents or credentials in the policy.
4. Configure the absolute path in the daemon's process environment. The
   installed unit reads `/etc/devcoordinator2/instance.env`. A checkout's
   `.env` cannot enable a policy. Apply a changed environment through the
   reviewed service upgrade. File contents are read on start of a run and
   checked again before a grant. Remove the exact row to revoke it. An
   approval added after launch does not promote an existing ordinary wait.
5. Start the intended managed test once and inspect `test.status` and
   `test.capacity.get`. A grant requires the registered owner, current
   executor and plan, unchanged source, configuration, selection and exact
   approval. A missing, invalid, revoked or stale policy gives no extra
   capacity. Ordinary work can still run under local limits. A peer or
   ownership failure can prevent execution. Resolve the cause without
   replaying an uncertain recovery or bypassing the broker.

For legacy wrappers, two execution slots and one collection slot cover the
local cost of coordination. Both roles share exclusive use of each approved host. A busy
local Auto queue alone does not occupy those slots. The administrator cap,
pressure pauses, named resources, normal test admission and drain still
apply. Lowering a cap or revoking a binding leaves active work intact.

### Pinned transports

Use this route only for an administrator-reviewed transfer program that
cannot build, run local tests, evaluate payloads or load arbitrary repository
code. Review its complete executable dependencies and SSH policy. A transport
must use the configured SSH target, account and worker identity, even when
recovering a partial transfer. It must not choose another server on failure.
This is scheduling for a trusted program, not a sandbox or a new SSH grant.

Check `execution.list` for the worker name and `health.transport_claims=true`.
The local worker and distinct destination worker must have registered
identities. The local execution account must own that destination. Install a
dedicated native Linux controller on the origin outside the checkout. Use a
canonical absolute path with no link components. List each additional
reviewed executable, script or configuration dependency in `dependencies`
(up to 32). These regular files must belong to root or the execution user,
be readable by that user, have no set-ID or group/other write bits, and be
at most 512 MiB each. Do not approve interpreters, general-purpose launchers,
mutable plug-in paths or software that reads code from its working directory.

For example, after a local check named `packet` produces `target/output.bin`,
add a direct process check like this one. The numeric host in the policy
coordinates with older wrappers. The destination in the declaration is
the actual registered server name.

```toml
[[test.all.check]]
name = "transfer"
tier = "development"
command = ["/opt/reviewed/transfer"]
consumes = [{ check = "packet", path = "target/output.bin" }]
env = { DC2_TRANSPORT = '{"destination":"runner","role":"execute","dependencies":[],"local_millicores":100,"local_memory_mb":64,"demand":{"cores":2,"memory_mb":128,"exclusive":["gpu"],"quiet":true}}' }
```

Declare all opaque inputs in `consumes`, even for digest-only reads.
Omit it for no inputs. Do not pass arguments or additional environment
variables. Use the standard search path. The executor checks the input
receipts again after admission and supplies `DEVCOORDINATOR_TRANSPORT_ID`
to the program. Choose `collect` for retrieval-only work. The authorized
role must match. Specify positive destination cores and memory in MiB.
The [worker demand rules](execution-hosts.md) also apply to disk, named
resources, devices and quiet measurements.

The origin charges 1–1,000 millicores (1,000 for one core) and a positive
memory estimate in MiB per active transport. Aggregate estimates must fit
the origin's logical cores and available memory. A destination wait frees
the local slot. Pauses, named reservations and the administrator maximum
still apply. Multiple transports to one server can run when both hosts have
room and the requested locks are compatible.

Preview as above and approve the entire binding under schema 2. Reapprove
after a change to the executable or pinned dependencies, destination or
worker identity, account, checkout identity, input/output declarations,
resource requirements or effective transport permissions. Edits to unrelated
sources and checks do not change this approval. Each individual run still
verifies its complete source, configuration, executor and plan at admission.
A missing or revoked approval, stale pin or incompatible worker blocks the
transport. It cannot fall back to an uncoordinated launch.

Exit successfully only after collecting and verifying all required results
and completing the controller's cleanup protocol. A failure or disconnect
after activation keeps the destination claim for [explicit recovery](execution-hosts.md#recover-a-transport-claim).

For continuous ownership by a ticket-aware controller and shared wrapper,
add `"verified_return":true` to the `DC2_TRANSPORT` object and request at
least one exclusive resource or a quiet measurement. For example, use
`"exclusive":["gpu"],"quiet":true` within `demand` for a quiet GPU run.
This changes the approval binding. Check `health.verified_transport_return`
and `health.transport_claims` in `execution.list`. Both must be true before
preview and at connection. Missing support blocks this choice. Existing
approvals with the field omitted retain their ordinary behavior.

Approve this mode only after reviewing both programs' recovery storage,
key handling, single-launch decision, result checks and cleanup of the
entire ticket directory. See the [verified return protocol](execution-hosts.md#verified-transport-return)
for the exact handoff, limitations and reconnection steps.

## Compose environment-file authorization

Repository `env_file` declarations grant no authority by themselves. The
allowlist is `root:root` mode 0640, regular, non-symlink, at most 64 KiB, and
not group/world writable:

```json
{
  "schema": 1,
  "authorizations": [
    {"repository_id": "r0123456789abcdef", "path": "deploy/dev.env"}
  ]
}
```

Each path is normalized, relative, and exact. Runtime use additionally proves
that the current file is regular, non-symlink, stays inside the worktree, and
remains Git-ignored. Missing or malformed policy refuses daemon startup;
missing authorization refuses the repository operation. Values are never read
into Coordinator metadata or results.

Only the root daemon loads and validates this policy. Thin CLI/MCP clients load
the socket and ordinary instance values, then submit requests to the daemon;
they need neither read nor write permission on the allowlist. Application
services and their APIs never receive the policy path or authorization data.

The installer accepts repeatable
`--compose-env-authorization REPOSITORY=RELATIVE_PATH`; it resolves the Git
common-root identity, proves the existing file is ignored and safe, merges the
private allowlist atomically, and adds the instance-file pointer without
removing prior authorizations.

### Scoped live changes

With the policy location already configured, trusted local callers and existing
server administrators can update one declared repository/file authorization
without restarting the daemon or reinstalling the instance:

```sh
devcoordinator2 call config.get
devcoordinator2 call deployment.preflight --params '{"path":"/path/to/repository","name":"web"}'
devcoordinator2 schema config.env.set
devcoordinator2 call config.env.set --params-file /absolute/authorization-request.json
devcoordinator2 call config.env.set --params-file /absolute/revocation-request.json
devcoordinator2 call config.reload --params '{"expected_revision":"REVISION"}'

```

Use the current `active_revision` from `config show`. Authorize/revoke preserve
every other entry and the file's owner and mode, atomically publish the private
policy, then activate it. Trusted local agents have standing owner approval to
manage declared development-file grants within the same-owner, non-production
boundary; do not request a separate conversational approval for each file
(DC2-2026-09-07-TRUSTED-DEVELOPMENT-CONFIG). Use the exact target through these
commands rather than editing the private policy or removing its checks.
Preflight does not grant access automatically. Revocation does not stop
already-running services, but subsequent Compose file use must pass the gate.

This permission preserves credential confidentiality and does not authorize
public-access changes, production changes, destructive data changes, or bypassing
host/tool approvals. Respect explicit project restrictions and later owner
directions. A missing development-file grant is normally something the trusted
agent can resolve through `config authorize`, not a reason to stop for another
owner decision.

Reload validates the complete policy at its existing location. Invalid input
leaves the active configuration unchanged; external edits and concurrent stale
updates return `configuration_conflict` rather than silently overwriting changes.
Show returns counts, active/stored revision fingerprints, reload state, and the
latest 20 value-free change receipts; the complete receipt history stays in the
authority database. Neither values nor private policy paths are returned.

The policy location and all other instance settings still require the reviewed
installation/restart workflow. An unconfigured policy location returns
`configuration_restart_required`; live changes never create another policy
location, rewrite the instance file, or bypass a refused host approval.

The installed service retains `ProtectSystem=full` and permits writes to its
existing `/etc/devcoordinator2` directory. Atomic publication needs permission
to create and rename a private temporary file in the policy's parent directory;
making only the policy file writable is insufficient. The rest of `/etc` stays
read-only. Upgrade older service units through the reviewed installer; do not
disable filesystem protection or move credentials to bypass a publication error.

The daemon holds an exclusive lifetime lease beside its Unix socket before
opening the database or recovering jobs. Duplicate startup preserves a live
listener. Missing owned sockets are recovered through directory events without
cancelling accepted operations; foreign replacement sockets/files are preserved.

## Harness capability sources

The capability source policy is a root-owned mode-0600 regular non-symlink
file. It lets the daemon read model catalogs from the same-owner harness CLI
without asking an agent to submit a report. Each harness is configured at most
once; the first valid source is used and sources are never unioned.

```json
{
  "schema": 1,
  "sources": [
    {
      "harness": "codex",
      "uid": 1000,
      "executable": "/home/developer/.local/bin/codex",
      "codex_home": "/home/developer/.codex"
    },
    {
      "harness": "antigravity",
      "uid": 1000,
      "executable": "/home/developer/.local/bin/agy",
      "home": "/home/developer"
    }
  ]
}
```

Codex discovery runs `debug models` and reads visible model entries and their
supported reasoning levels. Antigravity discovery runs `models` and accepts
only bounded lines with a valid model slug and an explicit effort suffix or
thinking label. The daemon clears the environment, sets the configured user's
`HOME`, uses the existing bounded subprocess timeout and output capture, and
never returns source paths, account identities, raw output, or errors.

A read through `agent.settings.get` or `agent.instruction.current` returns the
current state immediately. A missing or stale catalog for a supported harness
signals the existing maintenance worker. Concurrent reads share the attempt.
The worker keeps normal admission and lease controls and handles one provider
per turn. Failed attempts have a one-minute retry interval. Successful discovery
uses a one-hour refresh interval and a 24-hour default expiry. Reports still
honor their recorded expiry. A missing executable or failed discovery preserves
the last valid catalog, marked stale when expired. Recheck the same harness.
If it remains empty, verify the existing source configuration and installer
account. An absent provider does not establish support for any model.

## Persistent Telegram agent provider sources

The installation has one serialized Telegram agent. Its credentials remain in
the provider account's home directory. PostgreSQL retains the settings,
session identity, authorized inbox, routes, pending reviews and the latest
10,000 searchable conversation entries across the installation. Downloads
use a private directory removed at the end of the turn. Authorized history
contains message text, captions, media types and delivery metadata. It
excludes raw updates, credentials recognized by the redactor, link notices,
files and download URLs. Removing or replacing a link clears that chat's
index. An upgrade can index retained incoming messages and eligible queued
sends only. It cannot retrieve earlier deleted messages from Telegram.

Use **Reply** in a linked private Telegram chat to answer an agent.
For new private Agent Hub relays, direct sends and reviewed alerts with
an authenticated local Codex origin, DevCoordinator resumes the sending
chat automatically. This uses the same account and configured Codex
app-server socket as sketch replies. When that socket is unavailable,
pending replies wait for that exact account and chat. The Telegram
agent continues in its own session. An older message without a recorded
address cannot wake a chat.

The installation agent decides whether to notify subscribers. A busy,
disabled or unavailable agent never causes an automatic subscriber send.
Ordinary diagnostics go to the agent when enabled, linked and unfiltered,
even without subscribers. The owner-requested sketch albums, account link
commands and shared group clarification remain separate. See the
[agent inbox commands](contract-commands.md#reading-the-telegram-agent-inbox-during-a-turn).

The runtime source policy is a root-owned mode-0600 regular non-symlink JSON file.

```json
{
  "schema": 1,
  "sources": [
    {
      "provider": "codex",
      "uid": 1000,
      "executable": "/home/developer/.local/bin/codex",
      "home": "/home/developer",
      "codex_home": "/home/developer/.codex"
    },
    {
      "provider": "claude",
      "uid": 1000,
      "executable": "/home/developer/.local/bin/claude",
      "home": "/home/developer"
    }
  ]
}
```

The provider process receives that account's normal supplementary groups and
can use its existing `sudo` authorization. Saving a different global provider
in Agent Settings switches the Telegram agent to Codex, Claude or Antigravity.
The editor names the new provider before saving. Cursor, Other and repository
overrides change routing rules only. Codex is the default. The runtime keeps
one provider session, consumes Telegram text, captions, photos, audio, video,
documents, and voice notes, and resumes its durable inbox after a daemon or
Console restart. The daemon launches each turn with systemd under that
non-root UID. The account needs a working, authenticated CLI. An explicit
`DEVCOORDINATOR2_AGENT_RUNTIME_SOURCES_FILE` is authoritative. Otherwise the
daemon uses existing capability and Codex usage bindings and looks for
`claude` and `agy` in the same Codex account’s `~/.local/bin`. Configure
Antigravity with provider `antigravity` and the absolute path to `agy`.
Use the same account for all providers you want to switch between in Console.

The default `working_directory` value `/` selects
`$HOME/.devcoordinator2/telegram-agent` under the configured provider home.
The agent starts there on each turn and receives the effective absolute path
in `DEVCOORDINATOR2_AGENT_WORKSPACE`. It can keep durable preferences and
working knowledge in `MEMORY.md`. These notes survive restarts and provider
switches when the account and home stay the same. Keep credentials, raw chat
history and downloaded media out of this file.

The daemon creates missing directories as the provider account. The automatic
workspace must belong to that account and have mode 0700. Use a private,
single-link regular file owned by the account for `MEMORY.md` (mode 0600).
Symbolic links or unsafe ownership stop automatic setup. The daemon leaves
existing files and permissions intact. An explicitly configured absolute
directory other than `/` remains in use as supplied. Choose one dedicated to
the agent and protect it and its notes with the same permissions.

## Codex usage sources

The source policy is a root-owned mode-0600 regular non-symlink file. Each
entry explicitly binds one non-root Unix UID to that account's private
`CODEX_HOME` and installed Codex executable:

```json
{
  "schema": 1,
  "sources": [
    {
      "uid": 1000,
      "codex_home": "/home/developer/.codex",
      "executable": "/home/developer/.local/bin/codex"
    }
  ]
}
```

The daemon reads the producer's versioned `usage-v2` API. It requires the
source's `usage-v2/manifest.json`, verifies the socket and peer identity, and
resolves opaque repository keys through `localUsage/repositoryIdentity`.
It does not invoke a legacy usage command or open `usage/usage.sqlite3`.
Missing or unsupported sources become partial coverage; they never block
unrelated Coordinator functions and never contribute zeroes. Paths, UIDs,
account aliases, and per-source values are not returned by the API.

`api_socket` may select an existing CodexMulti app-server socket. When omitted,
it defaults to `CODEX_HOME/app-server-control/app-server-control.sock`; no new
server is started. Verify the exact-window integration described in
[the usage consumer contract](codex-usage-consumer.md) before relying on a
configured source's measurements.

The installer accepts repeatable `--codex-usage-account UNIX_ACCOUNT` for the
default `~/.codex` and `~/.local/bin/codex` locations, merges the private policy
atomically, and preserves previously configured sources.

The executable field remains part of the policy's installation identity; it
does not enable a SQLite fallback. A successful `not_found` result means the
producer has no history for that repository, which differs from an unavailable
source.

Retiring a source removes its exact UID entry from the private policy and
activates the changed policy through the reviewed installation lifecycle.
Usage-source changes are restart-required; `config.reload` currently reloads
only Compose environment-file authorizations. Preserve every other source,
the policy's root ownership and mode 0600, and the previous configuration for
recovery. The installer preserves existing entries, so omitting an account from
`--codex-usage-account` alone does not retire it.

Source retirement and data deletion are separate actions. Delete obsolete
accounting databases and their sidecars only with explicit disposal authority,
after checking exact file identities and active writers. Retain compact
before/after allocation and absence evidence. Preserve current usage-v2 data,
chat history, credentials and repository identity keys; an unsupported source
does not make its whole Codex home disposable.

## Enforcement

For an owner-confirmed trusted host, `devcoordinator2-tooling install console-access
--trusted-loopback enabled` changes only the existing edge configuration. It
preserves its owner, group, permissions and other settings. The next reviewed
activation enables Console access without an OIDC session for direct loopback
requests. Disable it with the same command and `--trusted-loopback disabled`.
Forwarded or cross-origin browser requests and deployment routes keep ordinary
authentication under this Console-only setting. To let trusted local agents
test authenticated deployment routes, set `EDGE_TRUST_LOCAL_AGENT=1` in the
private edge environment. Agents must connect directly from loopback and send
`X-DevCoordinator2-Agent: 1`; forwarded, cross-origin, and marker-free requests
still require the normal OIDC session and deployment grant. This marker is a
local-trust signal rather than a secret, defaults to disabled, and is stripped
before the request reaches the deployment.

`devcoordinator2-tooling check no-instance-data` scans committed content against the
untracked pattern list `instance/forbidden-strings.txt` and fails on any
match. Run it before every commit and in the acceptance checklist.
