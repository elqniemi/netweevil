/**
 * The feeds and the live data of a transit tool: one timetable (the default,
 * which sends what was sent before), several, or a saved feed set; runs that
 * several feeds have; and `realtime`.
 */

import { useEffect } from "react";
import { loadFeedSets, openTransitFeeds, setFeedChoice, useFeedChoice, useFeedSets, type TransitFeedsHost } from "./host";
import { choiceProblem, type RealtimeMode } from "./model";

const REALTIME: { value: RealtimeMode; label: string; title: string }[] = [
  { value: "off", label: "schedule", title: "Use the timetable only" },
  { value: "auto", label: "live where there is", title: "Use the live data of each feed that has some in time, and the schedule for the others" },
  { value: "required", label: "live, required", title: "Fail when a feed of the answer has no live data in time" },
];

export function FeedChoiceControl({ call, loaded, feedId }: { call: TransitFeedsHost["call"]; loaded: string[]; feedId: string | null }) {
  const choice = useFeedChoice();
  const sets = useFeedSets();
  const several = loaded.length > 1;
  useEffect(() => {
    if (several) void loadFeedSets(call).catch(() => undefined);
  }, [several, call]);
  const setIds = Object.keys(sets);
  const problem = choiceProblem(choice);
  const toggle = (id: string) => {
    const next = choice.feedIds.includes(id) ? choice.feedIds.filter((value) => value !== id) : [...choice.feedIds, id];
    setFeedChoice({ feedIds: next });
  };
  return (
    <div className="tf-choice">
      {several && (
        <label className="field">
          <span>Feeds</span>
          <select
            aria-label="Feeds"
            value={choice.kind}
            onChange={(event) => {
              const kind = event.target.value as typeof choice.kind;
              setFeedChoice({ kind, feedIds: kind === "several" && choice.feedIds.length === 0 ? [...loaded] : choice.feedIds.filter((id) => loaded.includes(id)), feedSet: kind === "set" ? choice.feedSet || setIds[0] || "" : choice.feedSet });
            }}
          >
            <option value="one">this timetable{feedId ? ` (${feedId})` : ""}</option>
            <option value="several">several as one network</option>
            <option value="set" disabled={setIds.length === 0}>
              a feed set{setIds.length === 0 ? " (none saved)" : ""}
            </option>
          </select>
        </label>
      )}
      {several && choice.kind === "several" && (
        <div className="tf-checks" role="group" aria-label="Feeds of the network">
          {loaded.map((id) => (
            <label key={id} className="tf-check">
              <input type="checkbox" checked={choice.feedIds.includes(id)} onChange={() => toggle(id)} />
              <span>{id}</span>
            </label>
          ))}
        </div>
      )}
      {several && choice.kind === "set" && (
        <label className="field">
          <span>Feed set</span>
          <select aria-label="Feed set" value={choice.feedSet} onChange={(event) => setFeedChoice({ feedSet: event.target.value })}>
            {setIds.map((id) => (
              <option key={id} value={id}>
                {sets[id].label ? `${sets[id].label} (${id})` : id}: {sets[id].feed_ids.join(", ")}
              </option>
            ))}
          </select>
        </label>
      )}
      {several && choice.kind !== "one" && (
        <label className="tf-check" title="A run that several feeds have is kept once unless this is on">
          <input type="checkbox" checked={choice.keepDuplicates} onChange={(event) => setFeedChoice({ keepDuplicates: event.target.checked })} />
          <span>Keep runs that several feeds have</span>
        </label>
      )}
      <label className="field">
        <span>Live data</span>
        <select aria-label="Live data" value={choice.realtime} onChange={(event) => setFeedChoice({ realtime: event.target.value as RealtimeMode })}>
          {REALTIME.map((option) => (
            <option key={option.value} value={option.value} title={option.title}>
              {option.label}
            </option>
          ))}
        </select>
      </label>
      <div className="tf-choice-foot">
        {problem && <span className="hint tf-error">{problem}</span>}
        <button type="button" className="tf-link" onClick={() => openTransitFeeds(choice.realtime !== "off" ? "live" : "feeds")}>
          {choice.realtime !== "off" ? "Live data sources" : "Feeds and sets"}
        </button>
      </div>
    </div>
  );
}
