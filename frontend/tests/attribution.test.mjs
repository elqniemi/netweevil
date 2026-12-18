import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { ATTRIBUTION, attributionHtml } from "../src/workspace/attribution.ts";

const root = new URL("../../", import.meta.url);
const read = (path) => readFileSync(new URL(path, root));

test("the attribution of the map has the phrase, the copyright notice, the logo and the address", () => {
  const html = attributionHtml("./");
  assert.ok(html.includes("Powered by NetWeevil"));
  assert.ok(html.includes("Copyright (c) 2026 Elmeri Niemi"));
  assert.ok(html.includes('href="https://github.com/elqniemi/netweevil"'));
  assert.ok(html.includes('src="./netweevil-logo.svg"'));
  // The attribution control of the map removes addresses with `data:`.
  assert.ok(!html.includes("data:"));
});

test("the attribution is the Attribution Information of the license", () => {
  const license = read("LICENSE").toString("utf8");
  assert.ok(license.includes(`Attribution Copyright Notice: ${ATTRIBUTION.copyright}\n`));
  assert.ok(license.includes(`Attribution Phrase (not exceeding 10 words): ${ATTRIBUTION.phrase}\n`));
  assert.ok(license.includes(`Attribution URL: ${ATTRIBUTION.url}\n`));
  assert.ok(license.includes("Graphic Image as provided in the Covered Code, if any: docs/assets/brand/logo.svg\n"));
});

test("each app has the logo of the license in its static files", () => {
  const logo = read("docs/assets/brand/logo.svg");
  for (const app of ["frontend", "web"]) {
    assert.deepEqual(read(`${app}/public/${ATTRIBUTION.logo}`), logo, app);
  }
});

test("both maps show the attribution", () => {
  for (const path of ["frontend/src/map/MapView.tsx", "web/src/map/MapView.tsx"]) {
    assert.ok(read(path).toString("utf8").includes("customAttribution: attributionHtml(import.meta.env.BASE_URL)"), path);
  }
});
