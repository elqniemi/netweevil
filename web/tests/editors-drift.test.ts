// The form editors are one body of code kept in two places: this app holds
// the source and `scripts/sync_editors.sh` copies it to the web console
// (`frontend/src`). A change made in only one of them fails this test.
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { expect, it } from "vitest";

const root = join(__dirname, "..", "..");
const here = join(root, "web", "src");
const there = join(root, "frontend", "src");

function files(dir: string, base = dir): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    return statSync(path).isDirectory() ? files(path, base) : [relative(base, path)];
  });
}

it.skipIf(!existsSync(join(there, "editors")))("the web console has the same form editor files", () => {
  const mine = files(join(here, "editors")).sort();
  expect(files(join(there, "editors")).sort(), "run scripts/sync_editors.sh").toEqual(mine);
  for (const file of [...mine.map((name) => join("editors", name)), join("state", "mapEdit.ts")]) {
    expect(readFileSync(join(there, file), "utf8") === readFileSync(join(here, file), "utf8"), `${file} differs from web/src: run scripts/sync_editors.sh`).toBe(true);
  }
});
