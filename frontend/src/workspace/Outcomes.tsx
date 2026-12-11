type Figure = [string, unknown];

interface Display {
  fieldLabel: (key: string) => string;
  fmtDuration: (seconds: number) => string;
  fmtDistance: (metres: number) => string;
  fmtValue: (key: string, value: unknown) => string;
}

interface RouteResult {
  label: string;
  error?: string;
  colorIndex: number;
  response: unknown;
}

// Prefer travel time and distance for routing. Never promote normal status flags.
const PRIORITY = [
  "total_travel_time_s", "travel_time_s", "duration_s", "total_duration_s",
  "total_distance_m", "distance_m", "feasible", "vehicles_used", "unassigned",
  "succeeded_count", "failed_count", "routed_pair_count", "unreachable_pair_count",
  "cell_count", "pair_count", "row_count", "candidate_count", "facility_count",
  "agents", "arrived", "simulated_s", "total_generalized_cost", "objective_value",
];

export function splitFigures(entries: Figure[]) {
  const values = new Map(entries);
  const keys = PRIORITY.filter((key) => values.get(key) != null).slice(0, 2);
  const lead: Figure[] = keys.map((key) => [key, values.get(key)]);
  return { lead, rest: entries.filter(([key]) => !keys.includes(key)) };
}

export function FigurePair({ entries, display }: { entries: Figure[]; display: Display }) {
  if (!entries.length) return null;
  const { fieldLabel, fmtDuration, fmtValue } = display;
  return (
    <dl className="outcome-figures">
      {entries.map(([key, value]) => (
        <div key={key}>
          <dt>{fieldLabel(key)}</dt>
          <dd>{typeof value === "number" && key.endsWith("_s") ? fmtDuration(value) : fmtValue(key, value)}</dd>
        </div>
      ))}
    </dl>
  );
}

/** Keep all results visible on the map until the reader chooses one. */
export function RouteComparison({ runs, figures, selected, onSelect, color, display }: {
  runs: RouteResult[];
  figures: (response: unknown) => Figure[];
  selected: number | null;
  onSelect: (index: number | null) => void;
  color: (index: number) => string;
  display: Display;
}) {
  const { fmtDuration, fmtDistance } = display;
  if (runs.length < 2) return null;
  return (
    <div className="outcome-routes">
      <div className="outcome-caption">
        <strong>Compare routes</strong>
        <button type="button" disabled={selected === null} onClick={() => onSelect(null)}>Show all on map</button>
      </div>
      <ul aria-label="Routes">
        {runs.map((run, index) => {
          const values = new Map(figures(run.response));
          const time = values.get("total_travel_time_s") ?? values.get("travel_time_s") ?? values.get("duration_s");
          const distance = values.get("total_distance_m") ?? values.get("distance_m");
          return (
            <li key={index}>
              <button type="button" aria-pressed={selected === index} onClick={() => onSelect(selected === index ? null : index)}>
                <span className="outcome-swatch" style={{ backgroundColor: color(run.colorIndex) }} />
                <span>{run.label}</span>
                {run.error ? <span className="run-error">Failed</span> : <>
                  <span>{typeof time === "number" && fmtDuration(time)}</span>
                  <span>{typeof distance === "number" && fmtDistance(distance)}</span>
                </>}
              </button>
            </li>
          );
        })}
      </ul>
      <strong>{runs[selected ?? 0]?.label}</strong>
    </div>
  );
}

type Tab = "summary" | "steps" | "table" | "json";
const labels = { steps: "Directions", summary: "Summary", table: "Table", json: "JSON" };

export function ResultTabs({ current, onPick, hasSteps }: { current: Tab; onPick: (tab: Tab) => void; hasSteps: boolean }) {
  const tabs: Tab[] = hasSteps ? ["steps", "summary", "table", "json"] : ["summary", "table", "json"];
  return (
    <div className="tabs" role="tablist" aria-label="Result views">
      {tabs.map((tab, index) => (
        <button key={tab} type="button" role="tab" aria-selected={current === tab} tabIndex={current === tab ? 0 : -1}
          className={current === tab ? "is-active" : ""} onClick={() => onPick(tab)}
          onKeyDown={(event) => {
            const count = tabs.length;
            const next = { ArrowRight: (index + 1) % count, ArrowLeft: (index + count - 1) % count, Home: 0, End: count - 1 }[event.key];
            if (next === undefined) return;
            event.preventDefault();
            onPick(tabs[next]);
            event.currentTarget.parentElement?.querySelectorAll("button")[next].focus();
          }}>
          {labels[tab]}
        </button>
      ))}
    </div>
  );
}
