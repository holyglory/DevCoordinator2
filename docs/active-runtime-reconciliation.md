# Reconcile an independently reproduced active runtime

Use this root-local installer operation only when the live four-binary release
differs from the protected installed manifest and an independent, root-private
rebuild proves the exact running files. It does not restart services, select a
database, finalize an older activation, change the authority marker, or move
source. Normal candidate qualification and activation remain separate.
This follows the trusted same-owner repair authority and verified binary
boundary recorded in [security-assumptions.md](../security-assumptions.md):
`DC2-2026-09-07-TRUSTED-AGENT-REPAIR-AUTHORITY` and
`DC2-2026-09-03-VERIFIED-LIVE-RUST-BINARIES`.

The independent input is a supported `InstallManifest`, owned by root and
private, whose four rebuilt files have distinct native identities from the
active bundle. Its canonical source must be clean `main` equal to `origin/main`;
both code revisions must be exact commits retained in that history. A writable
build-user bundle manifest or observation document cannot supply this proof.

Create a private root-owned directory for the reviewed plan, then run the
verified candidate tooling directly:

```sh
sudo "$REVIEWED_TOOLING" install active-runtime-plan \
  --rebuilt-manifest /var/lib/devcoordinator2/cutover/runtime-reproduction-924c7ccff4c9-20261128/rebuilt-manifest.json \
  --plan "$PRIVATE_PLAN_DIR/plan.json"
```

Review the returned runtime and preserved-authority commits and `plan_digest`.
The plan privately binds the actual daemon unit, fragment and drop-ins, PID,
process start and executable inode, CLI/tooling links, sibling executor and all
four executable hashes, sizes and embedded commits. It also retains the exact
previous protected manifest and hashes the selected database configuration,
physical PostgreSQL data directory, authority marker, instance/edge settings,
prior committed transaction and its finalized or zero-retirement pending
record. No credentials are returned.
The selected cluster's exact parent may use the approved dedicated PostgreSQL
account with mode 0700, as required by the existing authority setup. The
reconciler binds that parent and data directory to the configured service
principal and the actual selected postmaster; the marker itself must remain
root-owned mode 0600. No database ownership or access is changed.
The ordinary database role confirms its database name and connection backend.
`SHOW data_directory` is compared when permitted; an exact insufficient-privilege
response alone uses the independent backend/postmaster, PID-file and physical
working-directory proof instead. No superuser or settings-reading grant is
needed, and every other SQL error remains a refusal.
The authority marker may select a root-private transaction below historical
build-user directories. Their no-follow identities and metadata are pinned by
the plan; their ownership and access are not changed.

Apply that exact plan using the digest already reviewed:

```sh
sudo "$REVIEWED_TOOLING" install active-runtime-apply \
  --plan "$PRIVATE_PLAN_DIR/plan.json" --plan-digest "$REVIEWED_DIGEST"
```

Both operations share the existing installer admission lock and refuse an
outstanding installation drain. Apply repeats the complete observation before
and immediately after retaining immutable adoption evidence, then atomically
replaces only the protected runtime manifest. Evidence lives beside that
manifest under `active-runtime-adoptions/<plan_digest>/`; it contains the exact
previous manifest and protected adoption receipt. A retry after interruption
uses the same plan and digest. If replacement already succeeded, the receipt
must still match every bound authority/configuration and active-runtime fact.
Later receipt use permits a legitimate restart or restoration of the same
protected configuration and direct links: the current PID must be stable during
inspection, while binary identities, unit selection, content, permissions and
ownership must still match. A changed authority, receipt or configuration is
never excused by a new PID or replacement inode.

The next real activation accepts the code/authority revision difference only
through that exact protected matching receipt. Every other installation keeps
the original direct-equality requirement. Existing pending retirement remains
pending and unchanged; a code-only adoption is not a finalization receipt or
new live-acceptance evidence. A real subsequent activation creates its own
candidate authority and normal transaction.
