// The form editors are one body of code kept in two places: the browser app
// (`web/src`) holds the source and `scripts/sync_editors.sh` copies it here.
// A change made in only one of them fails this test.
import assert from "node:assert/strict";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const here = join(root, "frontend", "src");
const there = join(root, "web", "src");

function files(dir, base = dir) {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    return statSync(path).isDirectory() ? files(path, base) : [relative(base, path)];
  });
}

test("the form editors are the same files as in the browser app", { skip: existsSync(join(there, "editors")) ? false : "web/ is not in this checkout" }, () => {
  const mine = files(join(here, "editors")).sort();
  assert.deepEqual(mine, files(join(there, "editors")).sort(), "run scripts/sync_editors.sh");
  for (const file of [...mine.map((name) => join("editors", name)), join("state", "mapEdit.ts")]) {
    assert.equal(readFileSync(join(here, file), "utf8"), readFileSync(join(there, file), "utf8"), `${file} differs from web/src: run scripts/sync_editors.sh`);
  }
});
