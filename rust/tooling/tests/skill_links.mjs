import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { lstatSync, readFileSync, readdirSync, readlinkSync } from "node:fs";
import { extname, join } from "node:path";

const [, , tooling, runtime] = process.argv;
const report = JSON.parse(execFileSync(tooling, [
  "skills", "links", "verify", "--repo-root", process.cwd(), "--target-root", runtime,
]));
assert.equal(report.version, 4);
assert.equal(report.tree_digest_algorithm, "sha256-nul-v1");
assert.deepEqual(report.failures, []);
assert.equal(report.entries.length, 6);
assert.deepEqual(report.entries.map(e => e.skill).sort(), readdirSync(runtime).sort());

for (const { skill, source, source_snapshot } of report.entries) {
  assert.equal(source, join(process.cwd(), "skills", skill));
  assert.equal(readlinkSync(join(runtime, skill)), source);
  const paths = readdirSync(source, { recursive: true })
    .filter(p => !p.split("/").some(part =>
      part === "__pycache__" || part === ".DS_Store" || extname(part) === ".pyc"))
    .sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)));
  const chunks = [];
  for (const relative of [".", ...paths]) {
    const path = join(source, relative);
    const stat = lstatSync(path);
    assert.ok(stat.isFile() || stat.isDirectory());
    const kind = stat.isFile() ? "file" : "directory";
    chunks.push(Buffer.from(`${relative}\0${kind}\0${stat.mode & 0o7777}\0`));
    if (stat.isFile()) chunks.push(readFileSync(path));
    chunks.push(Buffer.of(0));
  }
  const expected = createHash("sha256").update(Buffer.concat(chunks)).digest("hex");
  assert.equal(source_snapshot.digest, expected, skill);
}
