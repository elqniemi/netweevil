// The side panels that replace the tool panel: one is open at a time.
import { describe, expect, it } from "vitest";
import { openProfiles, profilesOpen } from "../src/editors/profile/host";
import { openTimetable, timetableOpen } from "../src/editors/timetable/host";
import { openTransitFeeds } from "../src/editors/transit/host";
import { anySidePanelOpen, closeSidePanels } from "../src/editors/sidePanels";

describe("side panels", () => {
  it("opening one closes the others", () => {
    openProfiles();
    expect(profilesOpen()).toBe(true);
    openTransitFeeds("catalog");
    expect(profilesOpen()).toBe(false);
    openTimetable({ kind: "list" });
    expect(timetableOpen()).toBe(true);
    openProfiles();
    expect(timetableOpen()).toBe(false);
    expect(anySidePanelOpen()).toBe(true);
    closeSidePanels();
    expect(anySidePanelOpen()).toBe(false);
  });
});
