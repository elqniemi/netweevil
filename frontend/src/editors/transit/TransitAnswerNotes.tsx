/**
 * What a transit answer says beyond the journey: the feeds it used, its live
 * data (time of the data, cancelled runs, alerts) and the credits of the
 * feeds. Shown with every transit result in both apps.
 */

import { ageText, answerCredits, creditLine, delayText, legLiveText, type FeedUse, type LegRealtime, type RealtimeReport } from "./model";
import { openTransitFeeds } from "./host";

/** A transit time (seconds from the time origin) as a clock time of the feed's time zone. */
export function clockOf(seconds: number, origin: number | null, timeZone: string | undefined): string {
  if (origin != null) {
    try {
      return new Date((origin + seconds) * 1000).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit", timeZone });
    } catch {
      // An unknown zone: the time of day below.
    }
  }
  const day = ((seconds % 86400) + 86400) % 86400;
  return `${String(Math.floor(day / 3600)).padStart(2, "0")}:${String(Math.floor((day % 3600) / 60)).padStart(2, "0")}`;
}

interface Leg {
  leg_type?: string;
  route_short_name?: string;
  from_name?: string;
  to_name?: string;
  feed_id?: string;
  from_feed_id?: string;
  to_feed_id?: string;
  link?: string;
  realtime?: LegRealtime;
  /** Seconds after midnight of the service day, as the timetable has it. */
  departure_s?: number;
}

/** The live and feed notes of the legs: one line per ride with live data, and per walk between feeds. */
export function legNotes(legs: Leg[]): { index: number; text: string }[] {
  const notes: { index: number; text: string }[] = [];
  legs.forEach((leg, index) => {
    if (leg.realtime) notes.push({ index, text: `${leg.route_short_name ?? "ride"}: ${legLiveText(leg.realtime)}` });
    if (leg.link && leg.from_feed_id && leg.to_feed_id && leg.from_feed_id !== leg.to_feed_id) {
      notes.push({ index, text: `walk from ${leg.from_feed_id} to ${leg.to_feed_id}, linked by ${leg.link.replace("_", " ")}` });
    }
  });
  return notes;
}

export function TransitAnswerNotes({ service, result }: { service: unknown; result: unknown }) {
  const answer = (result ?? {}) as { realtime?: RealtimeReport; feeds?: FeedUse[]; legs?: Leg[] };
  const context = (service ?? {}) as { time_origin_unix_s?: number; agency_timezone?: string; feeds_not_loaded?: string[] };
  const origin = typeof context.time_origin_unix_s === "number" ? context.time_origin_unix_s : null;
  const clock = (seconds: number, _origin: number | null) => clockOf(seconds, origin, context.agency_timezone);
  const credits = answerCredits(service);
  const live = answer.realtime;
  const feeds = answer.feeds ?? [];
  const legs = answer.legs ?? [];
  const rides = legs.filter((leg) => leg.realtime);
  if (!live && feeds.length === 0 && credits.length === 0 && !context.feeds_not_loaded?.length) return null;
  return (
    <div className="tf-notes">
      {feeds.length > 0 && (
        <section>
          <h4>Feeds</h4>
          <ul>
            {feeds.map((feed) => (
              <li key={feed.feed_id}>
                <strong>{feed.feed_id}</strong> {feed.service_start_date} to {feed.service_end_date}
                {!feed.in_service && <span className="tf-error"> (no service at the requested time)</span>}
                {feed.merged_run_count ? (
                  <span className="hint">
                    {" "}
                    · {feed.merged_run_count} runs left out, also in {(feed.merged_into ?? []).join(", ")}
                  </span>
                ) : null}
              </li>
            ))}
          </ul>
          {context.feeds_not_loaded?.length ? <p className="hint">Not loaded, so not in the answer: {context.feeds_not_loaded.join(", ")}</p> : null}
          {legNotes(legs)
            .filter((note) => note.text.startsWith("walk from"))
            .map((note) => (
              <p key={note.index} className="hint">
                Leg {note.index + 1}: {note.text}
              </p>
            ))}
        </section>
      )}
      {live && (
        <section>
          <h4>
            Live data ({live.mode}){!live.used && <span className="hint"> · not used, the times are the schedule</span>}
          </h4>
          <ul>
            {live.feeds.map((feed) => (
              <li key={feed.feed_id}>
                <strong>{feed.feed_id}</strong>{" "}
                {feed.used ? (
                  <span>
                    data of {feed.data_time ? new Date(feed.data_time).toLocaleTimeString() : "unknown time"}
                    {feed.age_s != null ? ` (${ageText(feed.age_s)} old)` : ""}
                  </span>
                ) : (
                  <span className="hint">schedule: {feed.reason ?? "no live data"}</span>
                )}
              </li>
            ))}
          </ul>
          {rides.length > 0 && (
            <table className="tf-table">
              <thead>
                <tr>
                  <th>Ride</th>
                  <th>Planned</th>
                  <th>Expected</th>
                  <th>State</th>
                </tr>
              </thead>
              <tbody>
                {rides.map((leg, index) => {
                  const realtime = leg.realtime as LegRealtime;
                  const departure = realtime.scheduled_departure_s ?? leg.departure_s;
                  const delay = realtime.departure_delay_s ?? 0;
                  return (
                    <tr key={index}>
                      <td>
                        {leg.route_short_name ?? ""} {leg.from_name} → {leg.to_name}
                      </td>
                      <td>{departure != null ? clock(departure, origin) : ""}</td>
                      <td>{departure != null && realtime.status === "live" ? clock(departure + delay, origin) : ""}</td>
                      <td>{realtime.status === "live" ? delayText(realtime.departure_delay_s ?? realtime.arrival_delay_s) : legLiveText(realtime)}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
          {live.cancellations && live.cancellations.length > 0 && (
            <>
              <h4>Cancelled runs</h4>
              <ul>
                {live.cancellations.map((run) => (
                  <li key={`${run.feed_id}/${run.trip_id}/${run.stop_id}`}>
                    {run.route_short_name} to {run.headsign}, {clock(run.scheduled_departure_s, origin)} from {run.stop_name} <span className="hint">({run.feed_id})</span>
                  </li>
                ))}
              </ul>
            </>
          )}
          {live.alerts && live.alerts.length > 0 && (
            <>
              <h4>Alerts</h4>
              <ul>
                {live.alerts.map((alert) => (
                  <li key={`${alert.feed_id}/${alert.alert_id}`}>
                    <strong>{alert.header ?? alert.effect ?? "Alert"}</strong>
                    {alert.description ? <span> {alert.description}</span> : null}
                    {alert.url ? (
                      <>
                        {" "}
                        <a href={alert.url} target="_blank" rel="noreferrer noopener">
                          more
                        </a>
                      </>
                    ) : null}
                    {alert.leg_indexes?.length ? <span className="hint"> · legs {alert.leg_indexes.map((leg) => leg + 1).join(", ")}</span> : null}
                  </li>
                ))}
              </ul>
            </>
          )}
        </section>
      )}
      {credits.length > 0 && (
        <section className="tf-credits">
          <h4>Timetable data</h4>
          <ul>
            {credits.map((credit) => (
              <li key={credit.catalog_id}>{creditLine(credit)}</li>
            ))}
          </ul>
          <button type="button" className="tf-link" onClick={() => openTransitFeeds("credits")}>
            Feed catalogue credits
          </button>
        </section>
      )}
    </div>
  );
}
