import { useState, type ReactNode } from "react";

type Option = {
  key: string;
  group?: string;
  label: string;
  hint?: string;
  default?: unknown;
  when?: (form: Record<string, unknown>) => boolean;
};

const labels = new Set(["route_id", "trip_id", "analysis_id", "sequence_id", "batch_id", "scenario_id"]);

export function Options<F extends Option>({ fields, form, render, initiallyOpen, grid }: {
  fields: F[];
  form: Record<string, unknown>;
  render: (field: F) => ReactNode;
  initiallyOpen: boolean;
  grid: string;
}) {
  const [query, setQuery] = useState("");
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  const terms = query.toLowerCase().trim().split(/\s+/).filter(Boolean);
  const groups = new Map<string, F[]>();
  const common: F[] = [];
  for (const field of fields) {
    if (field.when && !field.when(form)) continue;
    const name = field.group || (labels.has(field.key) ? "Request label" : null);
    if (!name) common.push(field);
    else {
      const group = groups.get(name) ?? [];
      group.push(field);
      groups.set(name, group);
    }
  }
  const changed = (field: F) => {
    const value = form[field.key];
    if (!Object.hasOwn(form, field.key) || value === field.default || (value == null && field.default == null)) return false;
    if (value === "" && field.default == null) return false;
    return typeof value !== "object" || JSON.stringify(value) !== JSON.stringify(field.default);
  };
  const relevant = [...groups].filter(([name, list]) => list.some((field) => {
    const text = `${name} ${field.label} ${field.key.replaceAll("_", " ")} ${field.hint ?? ""}`.toLowerCase();
    return terms.every((term) => text.includes(term));
  }));
  const total = [...groups.values()].flat().filter(changed).length;
  return (
    <>
      {common.length > 0 && <div className={grid}>{common.map(render)}</div>}
      {groups.size > 0 && (
        <details className="analysis-options" open={initiallyOpen}>
          <summary onClick={(event) => {
            const heading = event.currentTarget;
            requestAnimationFrame(() => { if (heading.parentElement?.hasAttribute("open")) heading.scrollIntoView({ block: "nearest" }); });
          }}>Options {total > 0 && <span>{total} changed</span>}</summary>
          {groups.size > 3 && <input type="search" aria-label="Find an option" placeholder="Find an option" value={query} onChange={(event) => {
            setQuery(event.target.value);
            event.target.scrollIntoView({ block: "nearest" });
          }} />}
          {!relevant.length && <p role="status">No options match this search.</p>}
          {relevant.map(([name, list]) => {
            const count = list.filter(changed).length;
            const open = terms.length > 0 || expanded[name] === true;
            return (
              <details key={name} open={open} className="option-section"
                onToggle={(event) => {
                  const visible = event.currentTarget.open;
                  if (!terms.length) setExpanded((prev) => ({ ...prev, [name]: visible }));
                }}>
                <summary>{name} {count > 0 && <span>{count} changed</span>}</summary>
                {open && <div className={grid}>{list.map(render)}</div>}
              </details>
            );
          })}
        </details>
      )}
    </>
  );
}

type Profile = { profile_id: string; label: string; mode: string };

export function ProfileControl({ profiles, selected, compare, choose, toggle, children }: {
  profiles: Profile[];
  selected: string;
  compare?: string[];
  choose: (profile: string) => void;
  toggle: (profile: string) => void;
  children?: ReactNode;
}) {
  const others = profiles.filter((profile) => profile.profile_id !== selected);
  const comparisons = others.filter((profile) => compare?.includes(profile.profile_id));
  return (
    <div className="travel-profile">
      <label>Profile
        <select value={selected} title={profiles.find((item) => item.profile_id === selected)?.label} onChange={(event) => choose(event.target.value)}>
          {profiles.map(({ profile_id, label, mode }) => (
            <option key={profile_id} value={profile_id} title={label}>
              {label && label.length < 24 && profiles.length === 1 ? label : `${profile_id} (${mode})`}
            </option>
          ))}
          {!profiles.length && <option value="">No profile loaded</option>}
        </select>
      </label>
      {children}
      {compare && others.length > 0 && <details>
        <summary>Compare profiles{comparisons.length > 0 && ` (${comparisons.length} selected)`}</summary>
        {others.map((profile) => <label key={profile.profile_id}>
          <input type="checkbox" checked={compare.includes(profile.profile_id)} onChange={() => toggle(profile.profile_id)} />
          {profile.profile_id} ({profile.mode})
        </label>)}
      </details>}
    </div>
  );
}

const turnRestrictions = {
  key: "engine_mode",
  label: "Turn restrictions",
  type: "select" as const,
  default: "auto",
  group: "Turn restrictions",
  options: [
    { value: "auto", label: "Apply all restrictions" },
    { value: "ignore_multi_edge_restrictions", label: "Ignore multi-edge restrictions" },
  ],
};

export function withTurnRestrictions<F>(tool: { id: string; fields: F[] }) {
  return ["route", "od", "matrix", "accessibility"].includes(tool.id) ? [...tool.fields, turnRestrictions] : tool.fields;
}
