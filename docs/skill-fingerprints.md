# Verify a linked skill

Use the approved checkout and the runtime's actual skills directory. Run
`devcoordinator2-tooling skills links verify --repo-root "$source" --target-root "$skills"`.
Require a successful result, the expected entries, no failures and a direct
absolute link to each canonical skill. Check the installed tool's release
separately. A skill may be unchanged across several tool releases.

Record the approved Git commit and the tree ID for `skills/<name>`. Compare
the tracked file set, file bytes and executable modes against that tree. For
independent file pins use SHA-256 of each file's original bytes. Git object
IDs, a tool build ID and the tree digest below answer different questions.

## Reproduce the tree digest

Version 4 plans, verification results and skill link journals declare
`tree_digest_algorithm` as `sha256-nul-v1`. Each `source_snapshot.digest` is
the lowercase hexadecimal SHA-256 of one byte stream. Copied and divergent
directory snapshots use the same encoding. A regular file recorded on its own
uses ordinary SHA-256 of the file.

1. Begin with the skill directory itself, named `.`. Collect all descendants
   without following links. Skip entries named `__pycache__` or `.DS_Store`
   and entries whose final extension is `pyc`, including skipped subtrees.
   Include empty directories. Use `/` between relative path components.
2. After the root, sort the complete relative paths in ascending UTF-8 byte
   order. Use the original spelling, case and normalization. For non-UTF-8
   Unix names the tool sorts by the UTF-8 replacement form, retaining the
   raw filename order of the directory walk for ties. It emits the original
   bytes. Use valid Unicode names for portable verification.
3. Emit the four fields below for each entry, with a single zero byte **after
   each field**, including empty fields and the last field of the last entry.
   Add no header, newline or length. Feed the entire stream to a standard
   SHA-256 tool such as `sha256sum`.

| Field | Bytes |
| --- | --- |
| Path | Relative path as above, without a trailing slash |
| Kind | ASCII `directory`, `file`, `link` or `other` |
| Mode | ASCII decimal value of the no-follow mode masked with `0o7777`, including special bits |
| Content | Exact file bytes, literal link target bytes, or empty for directories and other objects |

On platforms without Unix modes the tool uses decimal 292 for read-only
and 438 otherwise, and UTF-8 replacement encoding for names and link text.
Canonical skill sources reject links. A backup can contain links. Never
follow one to compute its digest. Directory permissions affect this result,
so compare the same filesystem modes, including the root's setgid bit.

## Older receipts and recovery

Keep the original tool identity and reported value for versions 2 and 3.
Some older tools produced nonstandard results across multiple input chunks.
Do not treat an unlabelled value as independent proof or rewrite the record
from current files. Verify a fresh observation against the approved source.

Rollback retains each journal's version and checks recorded file and tree
digests using standard SHA-256. A matching older backup can be restored.
Missing or conflicting evidence stops recovery before replacement, even
with `--force`. Preserve the journal, backup and installed entry together.
Compare with independently retained original files, permissions and link
targets before a separate reviewed recovery. A newly observed digest cannot
authorize replacement of unverified data. Universal policy plans retain their
own schema and SHA-256 checks.
