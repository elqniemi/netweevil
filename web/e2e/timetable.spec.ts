import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { crc32 } from "node:zlib";
import type { Page } from "@playwright/test";
import { clickMap, expect, importSample, needMap, openTool, ready, test } from "./helpers";

// The timetable editor on a small made-up feed of the sample area: a new
// line drawn on the map in two variants, buses of the map area every ten
// minutes, the vehicles and a journey with and without the edit, then the
// edit saved, read again after a reload, and exported.

/** A zip with stored entries. */
function zip(files: Record<string, string>): Buffer {
  const parts: Buffer[] = [];
  const directory: Buffer[] = [];
  let offset = 0;
  for (const [name, content] of Object.entries(files)) {
    const data = Buffer.from(content);
    const sizes = Buffer.alloc(16);
    sizes.writeUInt32LE(crc32(data), 0);
    sizes.writeUInt32LE(data.length, 4);
    sizes.writeUInt32LE(data.length, 8);
    sizes.writeUInt16LE(name.length, 12);
    const local = Buffer.alloc(14);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0x21, 12);
    const central = Buffer.alloc(16);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE(20, 4);
    central.writeUInt16LE(20, 6);
    central.writeUInt16LE(0x21, 14);
    const tail = Buffer.alloc(14);
    tail.writeUInt32LE(offset, 10);
    parts.push(local, sizes, Buffer.from(name), data);
    directory.push(central, sizes, tail, Buffer.from(name));
    offset += 30 + name.length + data.length;
  }
  const listing = Buffer.concat(directory);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(Object.keys(files).length, 8);
  end.writeUInt16LE(Object.keys(files).length, 10);
  end.writeUInt32LE(listing.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...parts, listing, end]);
}

/** One bus line across the centre, every half hour both ways. */
function feed(): Record<string, string> {
  const stops = [
    ["w", "West", 53.218, 6.556],
    ["c", "Centre", 53.2185, 6.5665],
    ["e", "East", 53.2195, 6.577],
  ] as const;
  const times: string[] = [];
  const trips: string[] = [];
  const clock = (minutes: number) => `${String(Math.floor(minutes / 60)).padStart(2, "0")}:${String(minutes % 60).padStart(2, "0")}:00`;
  for (let start = 6 * 60, n = 0; start < 22 * 60; start += 30, n++) {
    for (const [direction, order] of [
      [0, stops],
      [1, [...stops].reverse()],
    ] as const) {
      const trip = `t${n}_${direction}`;
      trips.push(`r,d,${trip},${direction}`);
      order.forEach(([id], at) => times.push(`${trip},${clock(start + at * 4)},${clock(start + at * 4)},${id},${at + 1}`));
    }
  }
  return {
    "agency.txt": "agency_id,agency_name,agency_url,agency_timezone\na,A,https://example.org,Europe/Amsterdam\n",
    "calendar.txt": "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\nd,1,1,1,1,1,1,1,20260101,20271231\n",
    "routes.txt": "route_id,agency_id,route_short_name,route_long_name,route_type\nr,a,1,West - East,3\n",
    "stops.txt": `stop_id,stop_name,stop_lat,stop_lon\n${stops.map(([id, name, lat, lon]) => `${id},${name},${lat},${lon}`).join("\n")}\n`,
    "trips.txt": `route_id,service_id,trip_id,direction_id\n${trips.join("\n")}\n`,
    "stop_times.txt": `trip_id,arrival_time,departure_time,stop_id,stop_sequence\n${times.join("\n")}\n`,
  };
}

async function importFeed(page: Page, path: string) {
  await page.getByRole("tab", { name: "Data", exact: true }).click();
  await page.locator('input[type="file"][accept*=".zip"]').first().setInputFiles(path);
  await page.getByLabel("First service day").fill("2026-12-14");
  await page.getByLabel("Days", { exact: true }).fill("7");
  await page.getByRole("button", { name: "Import", exact: true }).click();
  await expect
    .poll(() => page.evaluate(async () => ((await (window as unknown as { netweevil: { engine(): { call(m: string, p: string): Promise<{ data: { active: { transit_feeds: string[] } | null } }> } } }).netweevil.engine().call("GET", "/v1/workspace")).data.active?.transit_feeds ?? []), { timeout: 120_000 })
    .toEqual(["buses"]);
}

test("a line in two variants and a frequency, checked, saved, read again and exported", async ({ page }) => {
  const folder = await mkdtemp(join(tmpdir(), "netweevil-timetable-"));
  try {
    const path = join(folder, "buses.zip");
    await writeFile(path, zip(feed()));
    await ready(page);
    await importSample(page);
    await needMap(page);
    await importFeed(page, path);

    // A journey for the comparison, in the transit route tool.
    await openTool(page, "Transit route");
    await clickMap(page, 0.3, 0.55);
    await clickMap(page, 0.7, 0.45);

    await openTool(page, "Edit timetables");
    await page.getByLabel("Name of the new edit").fill("Sample edit");
    await page.getByRole("button", { name: "New edit" }).click();

    // A new line: placing starts at once.
    await page.getByRole("button", { name: "New line" }).click();
    await expect(page.getByRole("button", { name: "Done placing" })).toBeVisible();
    for (const [x, y] of [
      [0.35, 0.65],
      [0.45, 0.55],
      [0.55, 0.45],
    ]) {
      await clickMap(page, x, y);
      await page.waitForTimeout(400);
    }
    await page.getByRole("button", { name: "Done placing" }).click();
    await expect(page.locator(".tt-stop-list li")).toHaveCount(3);

    // Two variants: the second is a copy of the first with one more stop.
    await page.getByRole("button", { name: "Variant", exact: true }).click();
    await page.getByRole("button", { name: "Only here" }).first().click();
    await page.getByRole("button", { name: "Copy of this one" }).click();
    await page.locator(".tt-change-title").last().click();
    await page.getByRole("button", { name: "Place stops on the map" }).click();
    await clickMap(page, 0.65, 0.35);
    await page.getByRole("button", { name: "Done placing" }).click();
    await expect(page.locator(".tt-stop-list li")).toHaveCount(4);
    await expect(page.locator(".tt-variants .tt-chip")).toHaveCount(2);

    // The buses of the map area every ten minutes, in both variants.
    await page.getByLabel("Add new changes to").selectOption("shared");
    await page.getByRole("button", { name: "Frequency" }).click();
    const card = page.locator(".tt-change").filter({ hasText: "Buses every 10 minutes" });
    await expect(card.locator(".tt-badges")).toContainText(/\+\d+/, { timeout: 60_000 });

    // Vehicles, and the journey with and without the edit.
    await page.getByRole("button", { name: "Effect", exact: true }).click();
    await page.getByRole("button", { name: "Count vehicles" }).click();
    await expect(page.getByRole("table", { name: "Fleet", exact: true })).toContainText("Vehicles");
    await page.getByLabel("Departure time").fill("2026-12-15T08:00:00+01:00");
    await page.getByRole("button", { name: "Route both" }).click();
    await expect(page.locator(".tt-compare")).toContainText("With the edit");

    // Saved, and read again after a reload.
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(page.getByText("Saved as version 1.")).toBeVisible();
    await page.reload();
    await expect(page.locator(".dataset-chip")).toContainText("groningen-centre", { timeout: 120_000 });
    await openTool(page, "Edit timetables");
    await page.getByRole("button", { name: /Sample edit/ }).click();
    await expect(page.locator(".tt-variants .tt-chip")).toHaveCount(2);

    // Exported: the edit as JSON and the changed parts as GTFS.
    await page.getByRole("button", { name: "Export and more" }).click();
    const json = page.waitForEvent("download");
    await page.getByRole("button", { name: "The edit as JSON" }).click();
    const document = JSON.parse(await readFile((await (await json).path())!, "utf8"));
    expect(document.edit_id).toBe("sample_edit");
    expect(document.variants).toHaveLength(2);
    expect(document.changes[0].op).toBe("set_headway");
    await page.getByRole("button", { name: "Export and more" }).click();
    const gtfs = page.waitForEvent("download");
    await page.getByRole("button", { name: "GTFS zip, the changed parts" }).click();
    expect((await gtfs).suggestedFilename()).toMatch(/\.gtfs\.zip$/);
  } finally {
    await rm(folder, { recursive: true, force: true });
  }
});
