# Giving one local check an operator file

An authorized supervisor on Linux can provide a private, noncredential input
to one registered native check. The child receives the read-only regular file
on standard input at offset zero. Cargo, other checks and ordinary runs keep
their existing standard input. No repository file has to change to start the
run.

Use this only within the trusted local account model in
[security-assumptions.md](../security-assumptions.md). One owner controls
these accounts, and existing development authority excludes credential
disclosure and production changes (`DC2-2026-09-07-TRUSTED-AGENT-REPAIR-AUTHORITY`).
The supervisor must know which program, arguments and configuration it
approves and control the files and their location throughout the run.
Review the program and its dependencies first. The program must keep the bytes private and must
not print them or pass the open descriptor to other processes. Governed
stdout and stderr are retained byte for byte. **Never supply credentials,
secrets or input requiring isolation from other trusted processes on this
account.**

## What to prepare

The non-root supervisor must hold two different regular files outside Git
checkouts, the registered worktree and `.devcoordinator` directories. Each
must be owned by the execution account, have one link and mode `0400`, and
be opened read-only. Keep them in an account-private directory. The input
must contain 1 byte to 64 MiB. The approval is a UTF-8 file of at most
8,192 bytes with seven lines, in order.

1. Independently established SHA-256 of the input.
2. Independently established SHA-256 of the exact native executable.
3. Approved SHA-256 of the exact bytes of `.devcoordinator.toml`.
4. Registered test name.
5. Exact resolved check name.
6. Canonical absolute path of the executable, matching the first command argument.
7. Canonical absolute path of the registered worktree.

Use lowercase hex for each digest. Obtain these values through the trusted
supervisor's approval process. Do not copy an approval or expected digest from
the project or derive the expected identity from an unverified candidate.
The supervisor supplies the files directly. The API accepts no private path,
payload or approval in the request.

Choose a direct, uncached process check in the active selection. The registered
command must start the reviewed ELF executable directly. It must be executable,
at most 512 MiB, owned by root or the caller, without group or other write
permission, set-ID bits or symlink components. Avoid wrappers, shells, package
managers and build tools. Shared or target environment overrides, database or
environment-file injection into the target, fixture roles, fan-out, expected
failures, qualification checks and remote transport are unsupported.

## Start and retry

These examples assume that the supervisor already holds the trusted files
named by the local shell variables `input` and `approval`. Keep file paths and
digests out of JSON, environment exports and command arguments. Use a private
local session with shell tracing disabled.

```sh
devcoordinator2 call test.start \
  --params '{"path":"/path/to/worktree","test":"suite","supervised_check":"reader"}' \
  --supervised-approval-fd 3 <"$input" 3<"$approval"
```

`supervised_check` selects the recipient. The flag identifies the independent
approval descriptor, which must be at least 3. Use `--params` or a JSON file
for the ordinary request. Standard input is reserved for the operator file.
The matching CLI and daemon exchange descriptors over their authenticated
local Unix connection. A JSON assertion alone always fails. Browser, bridge,
MCP and remote worker requests cannot perform this handoff.

The supervisor may reconnect through normal capacity waits. Keep the original
files available. Matching starts can attach to the same run only when the
source, configuration, selection, proof and input binding all agree.
An equivalent copy on a different inode is a different binding. Starts, history
and summaries expose an opaque `supervised_input_id` for comparison. It cannot
authorize another run. Retain the entire run ID, including the `-si` suffix
that protects supervised retries when an old receipt is incomplete.
The daemon checks the registered source, executor, plan and file identities
again before one delivery to the intended child.

To retry a failed check use its actual run ID and the original files.

```sh
devcoordinator2 call test.retry \
  --params '{"path":"/path/to/worktree","test":"suite","run_id":"RUN_ID","check":"reader","supervised_check":"reader"}' \
  --supervised-approval-fd 3 <"$input" 3<"$approval"
```

A valid retry keeps the binding, including when changed source requires fresh
prerequisites. The supervised child must execute again. Selected and retry
runs are diagnostic. Only a complete release run can provide release proof.

## When custody changes

A missing descriptor, replaced file or executable, changed approval or
configuration, or inconsistent receipt stops the affected operation. No file
is reopened by a project-supplied path. After a lost reply check `test.status`
and `test.history` before another submission. A daemon restart retains the
receipt without restoring custody. Retry only with the original intact binding.
When a new input or configuration is intended, establish the new approval
independently and issue a new `test.start`. This never authorizes cancelling
a different active run.
