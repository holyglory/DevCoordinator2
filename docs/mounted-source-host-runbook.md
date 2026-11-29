# Existing mounted source: checked host retarget and restore

This procedure changes the logical checkout path of an **already prepared local
fstab directory bind**. The repository remains on its original backing drive.
The parent operator owns project quiescence, Coordinator calls and application
acceptance. The root-local example owns only the exact fstab row, its generated
mount/automount units, the proven empty mountpoint directory and Git pointer
repair. It does not install a service or give the daemon write access to fstab.

The confirmed same-owner local-account boundary and root-local repair authority
`DC2-2026-09-07-TRUSTED-AGENT-REPAIR-AUTHORITY` in `security-assumptions.md` apply.
Coordinate one operator window; an administrator
must not edit fstab concurrently. A different fstab native identity or content,
unit override, endpoint replacement, changed backing identity or non-pending
Coordinator receipt stops this helper without discarding custody evidence.

## Identify the existing bind

Read the exact backing directory and existing logical primary from the native
mount table and the protected fstab. Use the accepted prepare receipt for the
destination. Derive both systemd unit names from those paths with
\`systemd-escape --path\`. Inspect a nonrecursive private bind of the old
endpoint's parent to verify the directory beneath the mount. Retain its actual
device, inode, owner, group and mode in private operation evidence. The helper
rechecks this identity after stopping the selected units.

Preserve the entire fstab record, including its source, options, dependencies,
dump/pass fields and spacing. Change only its target token. The proven empty
mountpoint moves with \`RENAME_NOREPLACE\` while the backing data stays on its
drive. A foreign or nonempty mountpoint requires separate review.

## Prepare the exact checked operation

1. Use the integrated mounted-relocation release, complete the project's
   agreed quiescence, and stop only its affected running consumers. Inspect
   checked-out source, backing aliases, process use, mount namespaces and
   current/rollback deployment bindings through the supported observations.
   An idle checkout can still have an affected frozen generation or a process
   using the backing path. Preserve its generation IDs, content, runtime
   receipts, grants, private inputs and persistent application data. Do not
   reapply or alter a frozen generation just to evade a typed refusal.
2. Ensure both approved endpoint parents exist and are unchanged, with the new
   endpoint absent. Obtain the native prepare receipt for the exact recorded
   project/repository/worktree IDs, revision, paths and idempotency key. It must
   say `method: retarget_bind_mount` and `state: prepared` (or its same pending
   `verified` replay). Keep the **original prepare request**, not a reconstruction
   using a new revision/key. A rename/copy receipt authorizes a different method.
3. Use the existing verified normal protocol client that waits for accepted
   long operations. Resolve its canonical actual file once. Do not use shell
   wrappers, an unverified replacement, secret arguments or a shortened client
   deadline. Parent owns observing every accepted call.
4. Build the operator example from the reviewed source into the declared build
   root. It is not an installed product command:

   ```sh
   CARGO_TARGET_DIR="<declared build directory>" \
     cargo build --locked -p devcoordinator2-tooling --example mounted_source_operator
   ```

Create a root-private mode-0600 request under the already approved protected
operation parent. All substituted IDs and UID/GID come from the real native
prepare/registration and existing non-root Git execution principal. For this
one known bare directory, `mode` includes `S_IFDIR` (decimal 16384). Do not guess
the owner or use root for Git:

```json
{
  "prepare": {
    "project_id": "<recorded project>",
    "repository_id": "<recorded physical repository>",
    "worktree_id": "<recorded primary checkout>",
    "old_path": "<exact existing primary>",
    "new_path": "<accepted new primary>",
    "expected_checkout_revision": 0,
    "idempotency_key": "<exact original key>"
  },
  "client": "<canonical verified normal protocol client executable>",
  "backing": "<existing bind source>",
  "git_uid": 1000,
  "git_gid": 1003,
  "mountpoint": { "dev": 0, "ino": 0, "mode": 16384, "uid": 0, "gid": 0 }
}
```

The shown revision, Git UID/GID and uncovered mountpoint GID are examples to
replace from the actual receipt, registered execution principal and repeated
private uncovered-directory proof. The operation directory must be
new, root-private and have a unique `dc2-bind-...` leaf. Keep its absolute path
outside either endpoint so history remains locatable after the old path
disappears. Record that path with the parent operation's private evidence.

```sh
DC2_BIND_HELPER='<exact reviewed built example executable>'
DC2_BIND_REQUEST='<root-private exact request JSON>'
DC2_BIND_JOURNAL='<protected operation parent>/dc2-bind-<unique marker>'
sudo "$DC2_BIND_HELPER" plan --request "$DC2_BIND_REQUEST" --journal "$DC2_BIND_JOURNAL"
```

`plan` freshly replays `project.checkout.relocate.prepare` with that original
request through the pinned client. It stores the exact receipt, backing and
parent identities, root-private opaque fstab-before/after copies, complete
fstab ACL/xattrs, and native identities for two fsynced same-directory staged
fstab files. It derives the old/new `.mount` and `.automount` names using
`systemd-escape --path`; effective units must be generated from this fstab,
with the exact source/target and no overrides/drop-ins. Review the private
plan/input before forward. A failed/incomplete plan has not moved any source;
retain its marker-bound evidence and do not run forward without a valid journal.

## Forward and durable commit

```sh
sudo "$DC2_BIND_HELPER" forward --journal "$DC2_BIND_JOURNAL"
```

The helper rereads the pending receipt from Coordinator, writes and fsyncs
`forward_intent`, and stops the old automount **before** its mount (also any
already selected new units from a retry). It verifies that neither PID 1 nor the
operator sees either endpoint mounted, checks the exact empty bare directory,
then moves that directory to the absent new endpoint without replacement.
There is no `mkdir` replacement, deletion, force unmount or lazy detach.

It atomically publishes only the pre-staged target-token change while comparing
the actual fstab native identity, reloads systemd, verifies the new generated
units and disappearance of the old selection, and starts the new automount and
mount. Git `worktree repair` runs through `setpriv` as the prepared non-root
principal with hooks and fsmonitor disabled. The backing inode is checked
again. `forward_ready` means the physical operation is ready for native verify;
it does **not** mean Coordinator committed it.

The parent now calls `project.checkout.relocate.verify` and then `.commit`
using the original relocation ID and fingerprint. Verify must observe the new
mount and absence of the old endpoint **inside the actual daemon namespace**,
as well as host/PID-1 topology. If an affected service namespace retains an old
bind or alias, repair only that owned service's lifecycle under the approved
quiescence; do not bypass native refusal or unmount other namespaces blindly.

Do not restart writers or deployments before the exact durable commit is known.
If the commit call's response is lost, replay the **original prepare request**
to discover whether it committed. Neither a cached pending JSON nor the local
operator stage can override a committed Coordinator result. After fresh commit:

```sh
sudo "$DC2_BIND_HELPER" finish --journal "$DC2_BIND_JOURNAL"
```

`finish` rereads the committed receipt and exact forward fstab/unit selection,
records `committed`, and retires only unchanged unused staging files. It retains
the private before/after snapshots and journal. The parent verifies persistent
mount generation, stable backing/file identities, registry/storage/deployment
IDs, Git primary and external linked pointers, then the product-declared
entrypoint and appropriate current/rollback start journey. Restore affected
services only under their existing ownership. Do not dispose of backing data.

## Restore while the relocation is still pending

If any pre-commit stage fails, preserve both endpoints and the private journal.
Do not cancel first or recreate the old directory. Run:

```sh
sudo "$DC2_BIND_HELPER" status --journal "$DC2_BIND_JOURNAL"
sudo "$DC2_BIND_HELPER" restore --journal "$DC2_BIND_JOURNAL"
```

Restore **freshly rereads Coordinator through the exact client itself**. It
accepts only the same pending prepared/verified relocation. A committed,
cancelled, missing, changed or unavailable receipt refuses before any unmount.
After a durable commit, continue forward at the new endpoint; a later reversal
requires its own new normal checked relocation.

While pending, restore writes `restore_intent`, stops selected new/old units,
finds the exact empty mountpoint inode at either endpoint, and moves it back
without replacement. It restores the exact original fstab bytes/owner/mode/ACL
from the pre-staged native file, reloads the old generated units, starts the old
automount/mount and repairs Git pointers as the existing non-root owner. This
also handles interruption immediately after the forward directory rename or
after fstab publication. A retry after the old path has returned still checks
all unit, backing and Git bindings; it does not skip repair. The parent then
verifies original native identity and entrypoint before `.cancel` of the same
pending relocation and resuming its consumers.

There is no automatic rollback on a command error: the required fresh durable
state may be unavailable. Never overwrite a changed fstab with a whole-file
backup, delete a reused endpoint, remove the backing tree, or suppress a native
refusal. Keep the exact journal and custody in place until the owner resolves
that concrete discrepancy.

## Rehearsal and its limits

The ignored `mounted_source_operator` example test uses unique marker-bound
paths under `/var/lib/devcoordinator2-rustint-*` and `/dev/shm`, and actual PID-1
mount/automount units. It runs the installed fstab generator with its documented
[`SYSTEMD_FSTAB` debugging override](https://systemd.io/ENVIRONMENT/) and private
input/output directories, publishing **only its four unique fixture units**
under `/run/systemd/system`. It never changes `/etc/fstab` or existing units.
Opening the selected directory triggers its real automount; root-private
unit identity records fence cleanup. This is a disposable systemd resource
namespace, not a private mount namespace invisible to PID 1.

```sh
CARGO_TARGET_DIR="<declared build directory>" \
  cargo test --locked -p devcoordinator2-tooling --example mounted_source_operator --no-run
# Use the exact test executable printed by that build; compile as the build user.
sudo -n env DC2_TEST_MOUNTED_GIT_UID='<existing non-root fixture account UID>' \
  DC2_TEST_MOUNTED_GIT_GID='<that account GID>' \
  '<exact printed test executable>' --ignored --test-threads=1 --nocapture
```

The acceptance covers a real interrupted forward rename and resumed forward,
forward/reverse/repeated restore, non-root external linked-Git repair, retained
dirty/untracked/ignored bytes and inodes, unchanged fstab metadata/attributes,
replaced endpoint and concurrent fstab refusals, fresh committed-state refusal,
and commit-only staging retirement. Its domain receipt callback is explicitly a
fixture; the control crate's mounted-relocation integration test separately
proves actual registry prepare/verify/commit. For a live project, retain the native
receipt, quiescence, daemon-namespace inspection and product entrypoint evidence.
