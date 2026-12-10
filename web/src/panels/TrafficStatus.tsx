/** What traffic the loaded dataset has: the historical set in use and the live entries. Shown with the live traffic tool. */

import { useCallback, useEffect, useState } from "react";
import { clearLiveTraffic, messageOf, trafficStatus, type TrafficStatus as Status } from "../state/extras";
import { setState, useStore } from "../state/store";

export function TrafficStatus() {
  const revision = useStore((s) => s.trafficRevision);
  const service = useStore((s) => s.service);
  const [status, setStatus] = useState<Status | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const refresh = useCallback(() => trafficStatus().then(setStatus).catch(() => setStatus(null)), []);
  useEffect(() => {
    if (service) void refresh();
  }, [refresh, revision, service]);
  if (!service || !status) return null;
  if (!status.enabled) return <p className="note">Traffic needs a car, truck or transit vehicle profile. Add one under Data.</p>;
  const active = status.live_active_entry_count ?? 0;
  return (
    <section className="section" aria-label="Traffic in use">
      <dl className="pairs">
        <dt>Speeds by time of day</dt>
        <dd>{status.traffic_id ? `${status.traffic_id}, ${status.bucket_minutes} min steps` : "none in use; add a traffic set under Data"}</dd>
        {status.current_bucket && (
          <>
            <dt>Now</dt>
            <dd>{status.current_bucket.label}</dd>
          </>
        )}
        <dt>Live entries</dt>
        <dd>
          {active} in effect{(status.live_entry_count ?? 0) > active ? `, ${(status.live_entry_count ?? 0) - active} expired` : ""}
        </dd>
        {status.last_swap?.unmatched_feature_ids?.length ? (
          <>
            <dt>Not in the dataset</dt>
            <dd>ways {status.last_swap.unmatched_feature_ids.join(", ")}</dd>
          </>
        ) : null}
      </dl>
      <div className="row-actions">
        <button
          type="button"
          className="btn btn-small"
          disabled={busy || (status.live_entry_count ?? 0) === 0}
          onClick={async () => {
            setBusy(true);
            try {
              await clearLiveTraffic();
              setMessage("All live entries are cleared.");
              setState((prev) => ({ trafficRevision: prev.trafficRevision + 1 }));
            } catch (error) {
              setMessage(messageOf(error));
            } finally {
              setBusy(false);
            }
          }}
        >
          Clear all live entries
        </button>
      </div>
      {message && (
        <p className="hint" role="status">
          {message}
        </p>
      )}
      <p className="hint">A route uses the updates when it has a departure time and its Traffic option is automatic. Entries expire after the time given with them.</p>
    </section>
  );
}
