import test from "node:test";
import assert from "node:assert/strict";
import { analyses, groups, search, utilities } from "../src/workspace/catalog.ts";
import { TOOLS } from "../src/tools/registry.ts";
import { TOOLS as browser } from "../../web/src/tools/catalog.ts";

for (const [app, tools] of [["console", TOOLS], ["browser", browser]]) {
  test(app + " exposes every registered tool exactly once and finds it by name", () => {
    let selected;
    const entries = [
      ...analyses(tools, tool => { selected = tool.id; }),
      ...utilities(() => {}, () => {}, () => {}, () => {}),
    ];
    assert.equal(new Set(entries.map(entry => entry.id)).size, entries.length);
    for (const tool of tools) {
      const match = search(entries, tool.label)[0];
      assert.ok(Object.hasOwn(groups, match.group));
      match.run();
      assert.equal(selected, tool.id);
    }
    for (const [term, id] of Object.entries({
      isochrone: "service_area", "cell layers": "cells", "edit timetables": "timetable",
      "compare road": "planner", "vehicle routing": "vrp", "snap nearest": "locate",
    })) assert.equal(search(entries, term)[0]?.id, id, term);
  });
}
