# Repository Configuration: `.devcoordinator.toml`

One small reviewed file at the repository root. Configuration is canonical
for commands and component meaning; the coordinator database is canonical
for live assignments, identities, state, users, grants, and observations.

## Governed-test schema 2

Browser journeys belong in this graph even when their entrypoint is a single
script that starts a temporary web server and browser internally. Launch the
declared test with `devcoordinator2 call test.start --params '{"path":"PATH","test":"NAME","tier":"release"}'`
(using the check's declared minimum tier), not the inner script directly
from the agent shell. A finite combined script owns cleanup of its temporary
server and browser; separate server/browser checks use `completion = "event"`
and `requires` as illustrated below. Ordinary file inspection and static checks
do not require a runtime declaration.

Declare a build as a required dependency when the journey consumes its output,
and verify the served source/build identity. An existing managed preview can
be the target only when its receipt matches the candidate; healthy service
status alone does not establish freshness. Keep publication instructions in
force and preserve the current preview while isolated checks run.

If an agent-shell attempt fails to bind loopback with `EPERM`, that is not
evidence that the governed executor is unavailable. Inspect active runs and
submit or observe the declared check before reporting a verification blocker.
The normal client has a [sandbox transport fallback](instance-configuration.md)
for socket `EPERM`; it preserves the same authorization. Do not work around a
governed authorization denial or change sandbox permissions to run the script.
DevCoordinator2 itself uses its repository's separate non-self-hosting workflow.

Local test services start with an open-file allowance of 8,192 and a hard
limit of 524,288. This gives a large test run room for its admission
connections, output streams and final report. The setting applies to the
executor and its child processes. Deployment builds, persistent services
and the host scheduler retain their own settings.

### Timing a local browser check

An administrator can request a temporary CPU reservation in the normal
`test.start` call. For a test named `acceptance` with a check named `browser`,
a full release request can use this form.

```sh
devcoordinator2 call test.start --params '{"path":"PATH","test":"acceptance","tier":"release","timed_checks":["browser"]}'
```

Omit `timed_checks` for ordinary execution. Each entry must resolve to a
distinct, already selected, uncached work check with a direct process in the
check phase. Composed runs accept target/check aliases. The request keeps
the same proof scope, dependencies, memory limits, concurrency settings and
speed targets. Start and status return the resolved names. A diagnostic
`test.retry` uses ordinary placement.

Only one local run can request the reservation at a time. While one or more
named checks hold execution permits, the run's transient systemd service
uses four complete physical cores, including all their hardware threads.
Concurrent sibling checks in that service share the same cores. Other
managed test services, including new arrivals, run on the remaining cores.
System activity outside those services can still compete for CPU time.

After the last timed permit ends, Coordinator restores access to the full
CPU list of the parent slice, including on failure or cancellation. The reservation belongs
to the transient services and ends with their removal on restart recovery.
Remote and supervised runs cannot request it. A host needs working systemd
CPU placement and at least five available whole cores. If placement cannot
be confirmed the measured check cannot start. No global setting changes.

### Declaring the test graph

```toml
schema = 2

[test]
default = "unit"            # lets callers omit the name when several tests exist

[test.unit]
timeout_seconds = 600       # outer systemd containment watchdog
cwd = "."                   # optional default for checks, repo-relative
env = { CI = "1" }          # optional default, string→string; additive only

[[test.unit.check]]
name = "unit"
tier = "development"
command = ["cargo", "test", "--locked", "--workspace"]

[test.unit.postgres]        # optional: test-scoped ephemeral PostgreSQL
image = "postgres:16-alpine"   # official postgres:<tag> (default), or a compatible
                                # image pinned as name@sha256:<64 lowercase hex>
database = "test"              # [a-z_][a-z0-9_]{0,62}
user = "test"
storage = "memory"             # optional, "memory" (default) or "disk"
# max_connections = 256        # optional, integer from 100 through 512

[test.complete]
timeout_seconds = 86400

[[test.complete.check]]
name = "build"
tier = "development"
command = ["npm", "run", "build"]
produces = ["dist/app.js"]  # immutable regular-file receipts, repo-relative

[[test.complete.check]]
name = "source-preflight"
tier = "development"
role = "preflight"
command = ["./scripts/check-source-integrity"]
invalidates = ["server", "browser"]
timeout_seconds = 60        # failure ceiling for this leaf

[[test.complete.check]]
name = "server"
tier = "pre-merge"
command = ["./scripts/start-test-server"]
requires = ["build"]
completion = "event"        # emits its exact event, then may stay alive
on_failure = "stop"         # only for evidence-invalidating/unsafe failure

[[test.complete.check]]
name = "browser"
tier = "release"
command = ["node", "verify.mjs"]
requires = ["server"]
timeout_seconds = 900
retained_artifacts = [
  { name = "production", path = "artifacts/browser", max_bytes = 536870912 },
]
diagnostic_sources = [
  { format = "playwright-json", path = "playwright/report.json" },
]

[[test.complete.check]]
name = "locale-cases"
tier = "pre-merge"
discover = ["./scripts/list-locales"]
case_command = ["./scripts/check-locale"]
requires = ["build"]
```

Every dependency-ready check or expanded case enters the host-wide adaptive
admission queue immediately. Repository configuration has no `max_parallel`,
worker-budget, CPU, memory, or client-override field. Checks may declare
`resources = [{kind="directory", id="build", access="exclusive"}]` (also
`database`, `port` and `source_snapshot`; access is `shared` or `exclusive`).
Directory aliases are normalized against the checkout, and overlapping parent
and child paths conflict. The existing broker reserves all of a check's claims
together, keeps them through discovery/cases or a live service, and releases them
on completion or cancellation. An earlier conflicting writer is not starved by
later readers; unrelated claims proceed. Real ordering and success requirements
still use `after` and `requires`. Checks whose declared output files or retained
trees overlap must have a dependency that waits for the earlier process to exit,
or conflicting resource claims. An undeclared output collision is rejected
before execution. Each process receives a path for temporary files in
`DEVCOORDINATOR_CHECK_SCRATCH`, the shared
`DEVCOORDINATOR_SHARED_ARTIFACTS`, a private
`DEVCOORDINATOR_DIAGNOSTICS_DIR`, a dedicated inherited structured-diagnostic
descriptor, and its exact run/check/case identity.

**Check scratch permissions before using private inputs.** The executor
provides a path under the current run. There is no setting that guarantees
mode `0700` or an empty access control list (ACL). A parent default ACL can
give another account write access to the new directory even with a restrictive
umask. Discovery, cases, fixtures and cleanup can use nested paths in the same
check tree. An empty directory alone does not establish exclusive use.

A native check may restrict its own new, empty, exclusive scratch directory
before first use. Open it without following links, verify the run, owner,
directory identity and trusted writers along the parent path, then use
`fchmod` on that descriptor to set `0700`. Leave ancestors and any shared,
reused or prior directories untouched. Create a fresh `0700` child exclusively
under the verified directory. Verify identity, effective permissions and both
access and default ACLs before writing. On Linux, changing the mode can mask
named permissions while leaving default ACLs for new files in place. If the
launcher cannot establish the protection it requires, stop before using the
inputs. Keep diagnostics and evidence directories for reports. The executor
provides no separate private input directory.

`diagnostic_sources` optionally declares structured reports written below the
leaf-specific `DEVCOORDINATOR_DIAGNOSTICS_DIR`. A declaration contains exactly
`format` and `path`; formats are `junit`, `playwright-json`, `rust-json`, and
`coordinator-json`. The Coordinator format is a strict schema-2 report for
native solver/container diagnostics: it carries the exact run/check/phase,
typed failure class, process exit or signal, bounded stream references and
byte counts, ownership labels, cleanup state, native-start state, retryability,
and the next supported action. A nonzero `failed_diagnostics` count always
fails the check, even when the reporting command exits zero.
Paths are normalized relative paths below that diagnostics directory, never
repository or host paths. The Rust executor extracts only bounded typed failure
fields for ordinary completion; raw report messages, stacks, stdout, and stderr
remain cold evidence available through explicit bounded log reads.

`completion = "process"` (default) uses the exact exit status. A long-lived
setup uses `completion = "event"` and emits one identity-bound result with
`devcoordinator2 emit-event passed|failed|unsafe`; the inherited descriptor,
not elapsed time, binds the event to that check. A passed long-lived process
stays available to dependents and is terminated during final cleanup. If it
exits early, downstream evidence is unsafe. `produces` paths are content-hashed
regular files; symlinks, missing files, path escape, and mutable receipts fail.

`retained_artifacts` declares required outputs for a direct process check.
Give each tree a unique `name` and a positive `max_bytes`. Omit `path` to
start with an empty, owner-only directory for this check and run.

```toml
retained_artifacts = [{ name = "images", max_bytes = 1677721600 }]
```

Write files to `DEVCOORDINATOR_OUTPUT_DIR` when one managed tree is declared.
For several trees, write under `DEVCOORDINATOR_OUTPUT_ROOT/<name>`. The
executor creates these directories inside the check's scratch space after
capacity is granted. Independent checks can use managed trees concurrently,
even with the same tree name. Only explicit repository paths participate in
overlap checks against other retained trees and `produces` files. The retained
copies expire with the run's evidence.

For a program that needs a fixed directory, set `path` to a literal
repository-relative directory. The executor records existing regular files
before launch and excludes unchanged files from the snapshot. It leaves the
originals alone. Changes under an ignored directory count too. Prefer managed
outputs when other processes might also write to the directory. Include
`DEVCOORDINATOR_RUN_ID` and `DEVCOORDINATOR_CHECK_NAME` in receipts and check
both values before using them as producer evidence. A timestamp or file hash
alone cannot identify the writer.

Each of up to eight trees can contain at most 4,096 regular files. The sum of
their declared byte limits cannot exceed 2 GiB. Trees must be disjoint, stable
while copied and free of links, aliases and special files. A successful command
that leaves a required tree empty fails verification. An ordinary failure can
still supply fresh diagnostics after cleanup. Unstarted, cancelled, timed-out
or unsafe processes supply no such snapshot. Use `produces` for reusable
regular files. Private project checks require their own explicit proof path
and [owner verification](project-automation-api.md#private-projects-opened-in-place).
See [reading a retained snapshot](contract-commands.md#testartifactcatalog--testartifactfile).

Every check declares its minimum `tier`: `development`, `pre-merge`, or
`release`. Tier selection is cumulative; only a fresh complete release run is
readiness evidence. `role = "preflight"` permits `invalidates` targets, which
compile to success dependencies and become `invalidated` when the preflight
fails. `timeout_seconds` on a check or expanded case is only a failure ceiling;
it never means success.

One-level case expansion uses either static `cases` plus `case_command`, or one
terminating `discover` command plus `case_command`. Discovery writes a single
JSON manifest to the inherited descriptor (maximum 2 MiB and 4,096 unique
bounded case IDs). Each case contributes only an argument array appended to the
reviewed `case_command`; it cannot replace the command, cwd, environment, or
expand recursively.

Each direct check, discovery step, and expanded case writes byte-complete
stdout and stderr directly to its own stable run folder. There is no stream
size cap and no interleaved aggregate copy. Repository configuration does not
control retention: administrators own the host-wide age and history-depth
boundaries, which default to 24 hours and three runs for each logical case.

`test start PATH --target api --target ui` composes those declarations into one
namespaced graph. Existing `--test` requests retain their behavior; `--test`
and `--target` cannot be combined. Use `--check api/build` for a qualified check
or `--case api/database=example` for an exact case, repeating flags as needed.
Selections include prerequisite and applicable cleanup closure. A separate start
still supersedes the previous invocation for the same checkout.

A check's optional `phase` is `setup`, `build`, `fixture`, `case`, `cleanup`,
`qualification`, or the default `check`. Cleanup is an uncached direct command:
it runs after its prerequisites settle, including failure and ordinary
cancellation, subject to its deadline and the final cgroup containment limit.
Reports distinguish summed execution time from elapsed time; missing elapsed
measurements stay unavailable.

An opt-in `cacheable=true` producer also declares `cache_inputs` and `produces`.
Inherited build environment is fingerprinted along with declared overrides;
Coordinator run identifiers and transport metadata are excluded. A cacheable
producer must not derive its output from those per-run identifiers. Expired
receipts and excess entries are pruned from the private cache.
`consumes=[{check="build",path="build/output.bin"}]` adds a success dependency
and requires the file still to match that producer's receipt. Reuse binds source,
configuration, executable bytes, declared inputs, consumed receipts and outputs.
Declare secondary toolchain/dependency identities as input files or produced
manifests. Missing, corrupt or changed evidence causes execution. Checks that
use injected database state and checks retaining rendered evidence execute afresh.

A failure-qualification preflight declares `phase="qualification"`,
`expect_failure=true`, `qualification_of="corrected"`, and the exact
`expected_failure` structured diagnostic fingerprint. `expected_exit_code`
defaults to 1 and may explicitly be 0 for a structured reporter. Other exits,
extra unrelated diagnostics and infrastructure failures do not qualify it.
The corrected target must also run and pass.

Each test-wide PostgreSQL declaration creates a disposable Docker container
for the run. The Coordinator labels it with the run identity, publishes it
only on loopback and generates fresh credentials for each run. The test
process receives `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `PGDATABASE`,
and `DATABASE_URL` through a caller-owned 0600 environment file (never via
argv or the unit's public environment). The container is removed on
completion, timeout, cancellation, supersession, daemon recovery, or the
next start. The Coordinator never copies declared or injected environment
values into summaries, metadata, metrics, or agent results. Commands must not
print those values because their stdout and stderr are retained byte-completely
as private cold evidence.

By default, the shared database uses a 1 GiB memory filesystem (`tmpfs`,
mode `0700`). For larger suites, set `storage = "disk"` in
`[test.<name>.postgres]` to use the container's own disposable disk space.
Both modes use `PGDATA=/var/lib/postgresql/data`. Cleanup removes the
container and its anonymous volumes. The setting accepts only `"memory"`
and `"disk"`. You cannot specify a size, path or volume name. Case templates
always use memory, even when the shared database uses disk. With
`cases_only = true` there is no shared database, so `"disk"` is invalid.

If parallel checks exhaust the shared server's connections, set
`max_connections` in `[test.<name>.postgres]` to an integer from 100 through
512. Omit the setting to keep the image's default startup command.
When you specify a limit, the Coordinator starts the server with
`postgres -c max_connections=<limit>`. A higher limit can use more memory
and allow more server processes. It does not change how many checks the
Coordinator admits at once.

Each test in a composed run keeps its own limit. The setting works with
either storage mode and affects only the shared test server. Case templates
and deployed databases keep their existing settings. The Coordinator rejects
`max_connections` when `cases_only = true` and accepts no custom startup
commands or arguments in the PostgreSQL declaration.

When you combine `storage = "disk"` with an explicit `max_connections` above
100, the disposable container gets a 1 GiB shared memory limit. PostgreSQL
can then allocate several temporary segments at once during parallel queries.
This memory is separate from the data directory. Other configurations keep
Docker's existing shared memory limit. The repository cannot set a size,
mount, command or host path.

The Coordinator samples the data directory and both filesystems during the
run and before cleanup. The peak is the highest observed size of this
server's directory. Short spikes between samples can be missed. Filesystem
capacity and minimum free space can reflect other disk users. A missing
measurement is unknown. The private database cleanup log includes the
observation even when the test succeeds.

For a failed run, the installation's Telegram agent can review the storage
mode, measurements, first PostgreSQL error category and error counts together
with the run, target, project and responsible chat when known. A full data
directory, full shared memory, permissions and connection failures are
reported separately. Consumer failures are counted only for that server,
with incomplete case counts marked. They can have other causes. Unrecognized
server messages, SQL, paths and connection details are never forwarded.
The agent decides whether to notify subscribers.

Test-wide PostgreSQL declarations create automatic **Database setup** and
**Database cleanup** dependency nodes. `test.start` accepts the graph without
waiting for provisioning; setup is admitted through the existing capacity broker.
Only checks selected from that test depend on its setup and receive its private
connection environment. Cleanup runs after their terminal results, including
failure or cancellation, and keeps its own status, logs and duration. Setup
failure blocks dependent checks while independent targets continue.
The returned phase names support check selection and retry. Selecting only a
database setup or cleanup phase runs that fixture and its cleanup without the
consumer checks; it remains diagnostic evidence and cannot establish readiness.

For independently selected database cases, set `cases_only=true` and declare
template inputs. Shared test-scoped PostgreSQL remains the default.

```toml
[test.database.postgres]
image = "postgres:16-alpine"
cases_only = true
[test.database.postgres.templates.seeded]
init_sql = ["tests/seed.sql"]

[[test.database.check]]
name = "cases"
tier = "development"
case_command = ["./scripts/database-case"]
cases = [
  {id="write-a", args=["a"], postgres="seeded"},
  {id="write-b", args=["b"], postgres="seeded"},
]
```

Only selected cases request their fixture. Each gets its own writable database
and private connection environment. The Coordinator owns the template instance,
initializes it from the declared SQL, analyzes it and disables connections before
cloning. Case credentials cannot unlock the template. The cache binds repository,
image identity, configured user and exact initialization bytes; invalid template
state forces creation. Idle templates expire after an hour, excess idle entries
are evicted, and active leases prevent automatic eviction. Restart recovery
removes only the instance's disposable fixtures. Each case retains separate
fixture, case and cleanup statuses and logs, including skipped work after a
failed fixture. Dynamic discovery can return the same optional `postgres`
template reference; `postgres="default"` selects an empty template.

Official PostgreSQL tags use the established preloaded-image path. A compatible
image outside that namespace must be immutable: the daemon pulls the exact
digest when absent, verifies the local repository digest, and then runs with
`--pull never`. Mutable derived-image tags are rejected. The image must honor
the standard `POSTGRES_USER`, `POSTGRES_PASSWORD`, and `POSTGRES_DB` entrypoint
contract and provide `pg_isready`; extensions remain repository-specific.

Validation rules:

- `schema` must be `2`. Schema 1, direct test commands, translation, and
  compatibility fallback are rejected.
- Every test declares one or more `[[test.<name>.check]]` tables. Every direct,
  discovery, and case command is a non-empty argv array. Shell strings are
  forbidden everywhere.
- `cwd` must resolve (realpath, after joining) inside the repository; `..`
  or symlink escape is rejected.
- Test and leaf `timeout_seconds` values are integers in [1, 86400]. The test
  value is outer containment; a leaf value is a failure ceiling.
- `env` values must not look like secrets (no key names matching
  token/secret/password/key patterns with literal values — reference
  secrets held outside the repository instead).
- Test names match `[a-z0-9][a-z0-9-]{0,63}`.
- Check names: `[a-z0-9][a-z0-9-]{0,63}`; names are unique, dependencies must
  exist, self-dependency and cycles are rejected, and `after`/`requires` may
  not repeat the same edge.
- Check `tier` is required and is `development|pre-merge|release`; a dependency
  cannot require a check excluded from its selected tier closure.
- Check `role` is `work|preflight` (default `work`). Only a preflight may
  declare non-empty `invalidates`; targets must exist, cannot invert tier
  closure, and become success-dependency edges before cycle validation.
- A check declares exactly one of `command`, `discover`+`case_command`, or
  static `cases`+`case_command`. Fan-out manifests and cases are finite,
  bounded, uniquely named, argument-only, and non-recursive.
- Check `completion` is `process|event`; `on_failure` is `continue|stop`.
- A check may declare at most eight unique `diagnostic_sources`. Every entry
  has exactly one supported format and one normalized leaf
  diagnostics-relative path; absolute paths, traversal, and backslashes are
  rejected.
- A direct process check may declare at most eight non-overlapping
  `retained_artifacts` tables. Names are unique check-style identifiers.
  Optional paths are normalized repository-relative directories outside
  `.git` and `.devcoordinator`. Positive byte limits total at most 2 GiB.
  Fan-out and event-completed checks cannot retain generic artifact trees.
- `DEVCOORDINATOR_*` environment names are reserved for exact runner identity,
  scratch, artifact, diagnostic, log, manifest, and event delivery.
- Full configuration validation checks every definition and rejects unknown
  keys with `repository_config_invalid`.

### Focused test runs

`test.start` and `test.retry` require valid TOML, shared settings, selected
test settings and every check needed for the request. This includes prerequisites,
preflight invalidation, qualification and applicable cleanup. Ambiguous names,
edges or tiers that prevent the Coordinator from identifying this set block
execution. A broken default reference also blocks a named request.

An unrelated draft can be incomplete. For example, a missing command in
`test.draft` allows `test.unit` to run, but blocks a run of `test.draft`
that needs that command. The response includes `config_diagnostics` with
field locations and safe explanations, one per affected test and at most
16 entries including any omission notice. Fix those drafts before full
configuration validation. Selection preserves the full file digest and
[proof requirements](contract-commands.md).

## Forbidden content (rejected by validation)

- Host filesystem paths outside the repository or approved deployment
  roots.
- Literal secrets of any kind.
- Docker socket operations, privileged flags, or raw Docker options.
- CPU/memory/PID admission values.
- Repository-selected retry, queue, evidence-retention, concurrency-budget,
  or resource-quota policies. Diagnostic selection/retry is a Coordinator
  command with fixed semantics, not repository authority.
- Public users and grants.

## Phase 3 schema: deployments (implemented)

```toml
[deployment.web]
source = ["checkout", "worktree"]   # "worktree" (default; live checkout), "checkout" (immutable
                                    # generations), or both — each enabled source is an independent
                                    # deployment instance (own identity, ports, data, generations)
domain = { checkout = "app", worktree = "app-dev" }   # per-source labels under the instance base
                                                      # domain; a plain string is allowed with one source
components = ["db", "api", "worker", "cache"]   # declared order; stop is reverse
build = ["npm", "run", "build"]                 # optional argv run as the caller before components start
ttl_seconds = 86400          # optional: temporary (preview) deployment, auto-stopped when expired
public = false               # true: the route needs no sign-in at the edge

[deployment.web.component.db]
type = "postgres"            # dedicated instance; persistent named volume, never deleted by stop/redeploy
image = "postgres:16-alpine"
database = "app"
user = "app"
# shared_from = "<deployment_id>/<component>"   # use another deployment's dedicated instance instead

[deployment.web.component.api]
type = "process"
command = ["npm", "run", "start"]   # argv only
cwd = "."
port = true                  # daemon leases a host port, injected as PORT
route = true                 # the domain routes to this component (optional when exactly one process/docker component leases a port)
health = { path = "/healthz", timeout_seconds = 60 }   # or { tcp = true, timeout_seconds = 30 }
env = { NODE_ENV = "production" }
depends_on = ["db"]          # narrow ordering within the declared order
independent_control = true   # default true: may be started/stopped/restarted alone
persistent_paths = ["var/data"]   # repo-relative data the product must never delete

[deployment.web.component.worker]
type = "process"
command = ["npm", "run", "worker"]
depends_on = ["db"]

[deployment.web.component.cache]
type = "docker"
image = "valkey/valkey:9.1.0-alpine"
command = []                 # optional container argv
env = {}
port = 6379                  # optional container port; published on a leased loopback port
volumes = ["data:/data"]     # named persistent volumes (daemon-owned names), never deleted by stop/redeploy

[deployment.web.component.stack]
type = "compose"
files = ["compose.yml", "compose.dev.yml"]  # or singular file = "compose.yml"
env_file = "deploy/dev.env"  # optional ignored repo-relative interpolation file;
                             # requires separate private instance authorization
services = ["bootstrap", "api", "worker"]  # optional subset; required with roles below
finite_services = ["bootstrap"]             # must exit 0 once per changed apply
independent_services = ["worker"]           # reviewed long-running service controls
build = true                 # build on apply; ordinary start never builds
port = true                  # leases PORT for Compose interpolation
route = true
timeout_seconds = 300        # 1..900; up to 21600 when finite_services is non-empty

[deployment.web.component.smtp]
type = "external"            # observed only, never owned or controlled
tcp = "127.0.0.1:25"
```

Explicit finite services may use a longer bounded execution deadline, including
when accompanied by an artifact server. The default remains 300 seconds; an
ordinary component without finite services remains limited to 900 seconds.

An explicitly all-finite Compose component may list every selected service in
`finite_services`. It completes with state `completed`, not `running`, only when
every selected service exits successfully. It cannot lease a service port,
publish a route, or declare a running-service health probe. Existing mixed
Compose deployments still require their non-finite services to remain running.
Unchanged apply and ordinary start preserve completed work instead of rerunning
it. A changed apply creates a new execution; failures retain diagnostics and do
not become completion evidence.

For a deployment composed entirely of finite workloads, a whole-deployment stop
can cancel an active apply. `stopping` means the request is accepted but cleanup
has not settled; `cancelled` is reported only after the owned candidate cleanup
succeeds. Cancellation cannot reverse an operation already sealed for commit.
No agent Docker access or runner privilege relaxation is involved. Explicit
deployment removal retains the normal exact-target/data-deletion controls.

Environment injected into every component of a deployment:
`DC2_DEPLOYMENT`, `DC2_COMPONENT`, `DC2_GENERATION`, `PORT` (own leased
port when `port` is set), `DC2_PORT_<NAME>` for every leased port in the
deployment, `DC2_POSTGRES_<NAME>_URL` for every dedicated or shared
PostgreSQL component, and `DATABASE_URL` when exactly one exists. Generated
PostgreSQL credentials live in private daemon state and reach components
only through 0600 environment files or container environment.

Instances are addressed as `<name>@<source>` (`web@checkout`, `web@worktree`);
a single-source deployment may be addressed as just `<name>`. A worktree
instance may use the checkout instance's database via `shared_from`.

Validation adds to the Phase 1 rules: component names `[a-z0-9][a-z0-9-]{0,31}`;
every listed component has a table and vice versa; `depends_on` references
earlier components only; at most one `route = true`. When `domain` is set and
no component declares `route = true`, a deployment with exactly one
port-leasing process/docker component routes to it implicitly (2026-08-24);
with several, `route = true` is required. `domain` labels
`[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?`; docker images
`name[:tag]` without privileged flags, host mounts, or socket access;
every `compose.files`/`compose.env_file` path stays inside the repository;
`finite_services` and `independent_services` are duplicate-free subsets of an
explicit `services` list and never overlap; at least one long-running service
remains. A changed apply removes/recreates the finite service containers,
requires successful completion, and retains bounded generation receipts.
Unchanged convergence and ordinary start/restart do not rerun finite services. An
independent service is addressed as `<component>/<service>` and exact-container
start/stop/restart never follows dependencies or touches unrelated services.
`env_file` remains inert unless private instance configuration separately
authorizes the exact deterministic repository ID and normalized relative path;
the file must remain ignored, regular, and non-symlink on every use. Its values
never enter repository configuration, Coordinator metadata, results, logs, or
argv. Because ignored files are deliberately absent from immutable checkout
generations, this exception is available only to worktree deployments.

Process `persistent_paths` identify data relative to the repository. Explicit
clean-commit candidates run in detached checkouts and cannot reuse these paths.
When the saved or proposed configuration declares them, keep using the
existing data directory. See [deployment diagnostics](deployment-diagnostics.md)
for the migration steps.

Use `deployment preflight` to inspect all missing environment authorizations
before apply touches runtime resources. Use `config authorize` only after the
exact grant is approved; it can activate an existing policy without a daemon
restart. After source or migration changes, use apply rather than restart.
Explicit status distinguishes the running components from current-source
readiness through `pending_apply` and `missing_components`. Completion receipts
retain the actual finite-service generation and execution timestamps; their
later observation time is not a new execution.
`shared_from` is exclusive with `image`/`database`/`user`.

## Reserved (later phases)

User, grant, Telegram, and route-publication settings are never repository
configuration.
