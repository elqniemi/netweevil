// The feed catalogue and several feeds: request bodies, the page's rules for
// requests to publishers, and what results say.
import { describe, expect, it } from "vitest";
import { DEFAULT_CHOICE, answerCredits, catalogFeedPath, creditLine, catalogPath, choiceProblem, correctionOf, delayText, feedSetId, importRequest, DEFAULT_IMPORT, legLiveText, setCorrection, withFeedChoice, EMPTY_FILTERS } from "../src/editors/transit/model";
import { planFetch, refusedText, type WantedRequest } from "../src/state/feedFetch";

const body = { feed_id: "bus", request: { route_id: "r" } };

describe("feed choice", () => {
  it("leaves a request without the new fields as it was", () => {
    expect(withFeedChoice(body, DEFAULT_CHOICE)).toBe(body);
    expect(withFeedChoice(body, null)).toBe(body);
    expect(JSON.stringify(withFeedChoice(body, { ...DEFAULT_CHOICE, feedIds: ["a", "b"] }))).toBe(JSON.stringify(body));
  });

  it("names several feeds, a set, duplicates and live data only when chosen", () => {
    expect(withFeedChoice(body, { ...DEFAULT_CHOICE, kind: "several", feedIds: ["bus", "rail"] })).toEqual({ request: body.request, feed_ids: ["bus", "rail"] });
    expect(withFeedChoice(body, { ...DEFAULT_CHOICE, kind: "set", feedSet: "north", keepDuplicates: true, realtime: "auto" })).toEqual({ request: body.request, feed_set: "north", duplicates: "keep", realtime: "auto" });
    expect(withFeedChoice(body, { ...DEFAULT_CHOICE, realtime: "required" })).toEqual({ ...body, realtime: "required" });
    // Duplicates mean nothing for one feed.
    expect(withFeedChoice(body, { ...DEFAULT_CHOICE, keepDuplicates: true, realtime: "auto" })).toEqual({ ...body, realtime: "auto" });
    expect(choiceProblem({ ...DEFAULT_CHOICE, kind: "several" })).toMatch(/at least one/);
    expect(choiceProblem({ ...DEFAULT_CHOICE, kind: "set" })).toMatch(/feed set/);
  });

  it("makes catalogue paths, imports and set names", () => {
    expect(catalogPath({ ...EMPTY_FILTERS, q: " helsinki ", country: "fi", realtime: true, bbox: [24.5, 60, 25.5, 60.5] })).toBe("/v1/transit-catalog?q=helsinki&country=FI&realtime=true&usable=true&bbox=24.5000%2C60.0000%2C25.5000%2C60.5000&limit=50");
    expect(catalogFeedPath("fi/hsl")).toBe("/v1/transit-catalog/feeds/fi/hsl");
    expect(importRequest(["fi/hsl"], DEFAULT_IMPORT, null)).toEqual({ feeds: ["fi/hsl"] });
    expect(importRequest(["fi/hsl"], { ...DEFAULT_IMPORT, serviceDays: 3, mirror: true }, "helsinki")).toEqual({ feeds: ["fi/hsl"], service_days: 3, clip: { dataset: "helsinki", buffer_m: 1000 }, mirror: true });
    expect(feedSetId(" Bus and Rail! ")).toBe("bus-and-rail");
  });

  it("keeps one correction per pair of stops, in either direction", () => {
    const a = { feed_id: "bus", stop_id: "1" };
    const b = { feed_id: "rail", stop_id: "9" };
    let corrections = setCorrection({ schema_version: 1, links: [] }, a, b, { forbidden: true });
    corrections = setCorrection(corrections, b, a, { time_s: 120 });
    expect(corrections.links).toEqual([{ from: b, to: a, both_ways: true, time_s: 120 }]);
    expect(correctionOf(corrections, a, b)?.time_s).toBe(120);
    expect(setCorrection(corrections, a, b, null).links).toEqual([]);
  });
});

describe("results", () => {
  it("reads credits, delays and live states", () => {
    expect(answerCredits({ feed_id: "fi_hsl", credit: { catalog_id: "fi/hsl", license: "CC-BY-4.0" } })).toEqual([{ feed_id: "fi_hsl", catalog_id: "fi/hsl", license: "CC-BY-4.0" }]);
    expect(answerCredits({ credits: [{ feed_id: "a", catalog_id: "x/a", license: "unknown" }] })).toHaveLength(1);
    expect(answerCredits({ feed_id: "a" })).toEqual([]);
    expect(delayText(185)).toBe("+3 min");
    expect(delayText(-60)).toBe("-1 min");
    expect(delayText(20)).toBe("on time");
    expect(legLiveText({ status: "live", departure_delay_s: 120 })).toBe("live +2 min");
    expect(legLiveText({ status: "no_data" })).toMatch(/schedule/);
  });
});

describe("requests to publishers", () => {
  const request = (headers: WantedRequest["headers"], keyed = false): WantedRequest => ({ url: "https://feeds.example/f.zip", head: false, headers, keyed, public_url: "https://feeds.example/f.zip", host: "feeds.example" });

  it("stops at a redirect when a key could follow it", () => {
    expect(planFetch(request([])).init.redirect).toBe("follow");
    expect(planFetch(request([], true)).init.redirect).toBe("error");
    const keyed = planFetch(request([{ name: "X-Api-Key", value: "k", same_host_only: true }]));
    expect(keyed.init.redirect).toBe("error");
    expect(keyed.init.credentials).toBe("omit");
    expect(keyed.init.cache).toBe("no-store");
    expect(keyed.headers).toEqual({ "X-Api-Key": "k" });
  });

  it("leaves out what a page cannot send and what needs a preflight", () => {
    const plan = planFetch(
      request([
        { name: "Accept-Encoding", value: "gzip", same_host_only: true },
        { name: "User-Agent", value: "x", same_host_only: false },
        { name: "If-Modified-Since", value: "Wed, 01 Jan 2030 00:00:00 GMT", same_host_only: false },
        { name: "If-None-Match", value: '"v1"', same_host_only: false },
        { name: "Accept", value: "*/*", same_host_only: false },
      ]),
    );
    expect(plan.headers).toEqual({ Accept: "*/*" });
    expect(plan.known).toEqual({ lastModified: "Wed, 01 Jan 2030 00:00:00 GMT", etag: '"v1"' });
    // A dropped key header does not force `redirect: "error"`.
    expect(plan.init.redirect).toBe("follow");
  });

  it("names the host and never the address in a refusal", () => {
    const text = refusedText("feeds.example", true);
    expect(text).toContain("feeds.example");
    expect(text).not.toContain("f.zip");
    expect(text).toMatch(/choose it|feed proxy/);
  });
});

describe("credits", () => {
  it("shows each name of an attribution once", () => {
    expect(creditLine({ catalog_id: "fr/x", license: "etalab-2.0", attribution: "A (https://a.example); D1; D2; D1; D2" })).toBe("A (https://a.example); D1; D2 (etalab-2.0)");
    expect(creditLine({ catalog_id: "fr/x", license: "unknown" })).toBe("fr/x (licence unknown)");
  });
});
