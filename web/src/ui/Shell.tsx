import { openProfiles } from "../editors/profile/host";
import { openTimetable } from "../editors/timetable/host";
import { openTransitFeeds } from "../editors/transit/host";
import { anySidePanelOpen, closeSidePanels } from "../editors/sidePanels";
import { setCellBrush, useCellBrush } from "../state/cellBrush";
import { clickTarget, setClickTarget, useMapEdit } from "../state/mapEdit";
import { useEffect, useMemo, useRef, useState } from "react";
import { formatBytes } from "../engine/budget";
import { automaticMemoryLimit, currentBudget, deviceMemoryGib, engine, largestWorkerBytes, measureMemory, memoryProbe, setMemoryLimit } from "../state/engine";
import { shareUrl } from "../state/share";
import { clearAll, resolvedTheme, setState, useStore, type Basemap, type Theme } from "../state/store";
import { GROUP_LABELS, GROUP_ORDER, TOOLS } from "../tools/catalog";
import { copyText } from "../geo/export";
import { fieldLabel, fmtValue } from "./format";
import { Icon } from "./icons";
import { JobRow } from "./JobRow";

// --- Top bar --------------------------------------------------------------------------

function MemoryMeter() {
  const pool = useStore((s) => s.pool);
  if (!pool || pool.budgetBytes <= 0) return null;
  const share = pool.usedBytes / pool.budgetBytes;
  // Shown only when memory is worth a thought: a job is running, or most of the limit is in use.
  const working = pool.workers.some((worker) => worker.role === "job");
  if (!working && share < 0.6) return null;
  const tone = share > 0.9 ? "error" : share > 0.75 ? "warn" : "plain";
  return (
    <button type="button" className={`meter meter-${tone}`} title="Memory the engine holds, of the limit set in Settings" onClick={() => setState({ settingsOpen: true })}>
      <span className="meter-track">
        <span className="meter-fill" style={{ width: `${Math.min(100, share * 100)}%` }} />
      </span>
      <span className="meter-text">
        {formatBytes(pool.usedBytes)} of {formatBytes(pool.budgetBytes)}
      </span>
    </button>
  );
}

export function TopBar() {
  const service = useStore((s) => s.service);
  const jobs = useStore((s) => s.jobs);
  const jobsOpen = useStore((s) => s.jobsOpen);
  const sidebarOpen = useStore((s) => s.sidebarOpen);
  const running = jobs.filter((job) => job.state === "running");
  const failed = jobs.filter((job) => job.state === "failed").length;
  const [copied, setCopied] = useState(false);
  return (
    <header className="topbar">
      <button type="button" className="icon-btn" aria-label={sidebarOpen ? "Hide the side panel" : "Show the side panel"} aria-pressed={sidebarOpen} onClick={() => (anySidePanelOpen() ? closeSidePanels() : setState({ sidebarOpen: !sidebarOpen }))}>
        <Icon name="panel" />
      </button>
      <span className="wordmark">NetWeevil</span>
      {service && (
        <button type="button" className="dataset-chip" title="Stored data" onClick={() => { closeSidePanels(); setState({ panel: "data", sidebarOpen: true }); }}>
          <Icon name="layers" size={14} />
          <span className="dataset-name">{service.dataset.dataset_id}</span>
        </button>
      )}
      <button type="button" className="search-button" onClick={() => setState({ paletteOpen: true })}>
        <Icon name="search" size={14} />
        <span>Search analyses and actions</span>
        <kbd>Ctrl K</kbd>
      </button>
      <span className="spacer" />
      <MemoryMeter />
      {service && (
        <button
          type="button"
          className="icon-btn"
          aria-label="Copy a link to these points and options"
          title={copied ? "Link copied" : "Copy a link to these points and options"}
          onClick={async () => {
            await copyText(shareUrl());
            setCopied(true);
            setTimeout(() => setCopied(false), 1600);
          }}
        >
          <Icon name={copied ? "check" : "link"} />
        </button>
      )}
      <button type="button" className={`jobs-button${jobsOpen ? " is-open" : ""}`} aria-expanded={jobsOpen} onClick={() => setState({ jobsOpen: !jobsOpen })}>
        <Icon name="jobs" />
        <span>Jobs</span>
        {running.length > 0 && <span className="count count-accent">{running.length} running</span>}
        {running.length === 0 && failed > 0 && <span className="count count-error">{failed} failed</span>}
      </button>
      <button type="button" className="icon-btn" aria-label="Settings" title="Settings" onClick={() => setState({ settingsOpen: true })}>
        <Icon name="settings" />
      </button>
    </header>
  );
}

// --- Jobs -----------------------------------------------------------------------------

export function JobsPanel() {
  const jobs = useStore((s) => s.jobs);
  const open = useStore((s) => s.jobsOpen);
  const [now, setNow] = useState(Date.now());
  const anyRunning = jobs.some((job) => job.state === "running");
  useEffect(() => {
    if (!open || !anyRunning) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [open, anyRunning]);
  if (!open) return null;
  return (
    <aside className="floating jobs" aria-label="Jobs">
      <header className="floating-head">
        <h2>Jobs</h2>
        <button type="button" className="icon-btn" aria-label="Close" onClick={() => setState({ jobsOpen: false })}>
          <Icon name="close" />
        </button>
      </header>
      {jobs.length === 0 ? <p className="placeholder floating-empty">Imports and loading show up here, with their progress.</p> : <ul className="job-list">{jobs.map((job) => <JobRow key={job.id} job={job} now={now} />)}</ul>}
    </aside>
  );
}

// --- Command palette ---------------------------------------------------------------------

interface Command {
  id: string;
  label: string;
  group: string;
  detail?: string;
  run: () => void;
}

function commands(): Command[] {
  const list: Command[] = [];
  for (const group of GROUP_ORDER) {
    for (const tool of TOOLS.filter((entry) => entry.group === group)) {
      list.push({ id: `tool:${tool.id}`, label: tool.label, group: GROUP_LABELS[group], detail: tool.description, run: () => setState({ tool: tool.id, panel: "tool", sidebarOpen: true }) });
    }
  }
  const action = (id: string, label: string, run: () => void) => list.push({ id, label, group: "Actions", run });
  action("data", "Open stored data and imports", () => setState({ panel: "data", sidebarOpen: true }));
  action("profiles", "Create or edit travel profiles", () => openProfiles());
  action("feeds", "Transit feeds: catalogue, feed sets, links and live data", () => openTransitFeeds());
  action("timetable", "Edit timetables: new lines, frequencies, variants", () => openTimetable({ kind: "list" }));
  action("jobs", "Show jobs", () => setState({ jobsOpen: true }));
  action("settings", "Open settings", () => setState({ settingsOpen: true }));
  action("clear", "Remove all points and the result", clearAll);
  action("light", "Use the light theme", () => setState({ theme: "light" }));
  action("dark", "Use the dark theme", () => setState({ theme: "dark" }));
  action("system", "Follow the device theme", () => setState({ theme: "system" }));
  action("share", "Copy a link to these points and options", () => void copyText(shareUrl()));
  return list;
}

export function CommandPalette() {
  const open = useStore((s) => s.paletteOpen);
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const input = useRef<HTMLInputElement | null>(null);
  const all = useMemo(commands, [open]);
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  const matches = all.filter((command) => {
    const text = `${command.label} ${command.group} ${command.detail ?? ""}`.toLowerCase();
    return words.every((word) => text.includes(word));
  });
  useEffect(() => {
    if (open) {
      setQuery("");
      setIndex(0);
      input.current?.focus();
    }
  }, [open]);
  if (!open) return null;
  const close = () => setState({ paletteOpen: false });
  const choose = (command: Command | undefined) => {
    if (!command) return;
    close();
    if (command.id.startsWith("tool:") || command.id === "data") closeSidePanels();
    command.run();
    // Keyboard users continue in the panel the command opened.
    if (command.id.startsWith("tool:") || command.id === "data") {
      requestAnimationFrame(() => document.querySelector<HTMLElement>("#panel select, #panel button:not([role=tab])")?.focus());
    }
  };
  let lastGroup = "";
  return (
    <div className="scrim" onMouseDown={(event) => event.target === event.currentTarget && close()}>
      <div className="palette" role="dialog" aria-label="Search analyses and actions">
        <div className="palette-input">
          <Icon name="search" />
          <input
            ref={input}
            type="text"
            value={query}
            placeholder="Search analyses and actions"
            aria-label="Search"
            role="combobox"
            aria-expanded="true"
            aria-controls="palette-list"
            aria-activedescendant={matches[index] ? `cmd-${matches[index].id}` : undefined}
            onChange={(event) => {
              setQuery(event.target.value);
              setIndex(0);
            }}
            onKeyDown={(event) => {
              if (event.key === "ArrowDown") {
                event.preventDefault();
                setIndex((current) => Math.min(matches.length - 1, current + 1));
              } else if (event.key === "ArrowUp") {
                event.preventDefault();
                setIndex((current) => Math.max(0, current - 1));
              } else if (event.key === "Enter") {
                event.preventDefault();
                choose(matches[index]);
              } else if (event.key === "Escape") {
                close();
              }
            }}
          />
        </div>
        <ul className="palette-list" id="palette-list" role="listbox">
          {matches.length === 0 && <li className="placeholder palette-empty">Nothing matches "{query}".</li>}
          {matches.map((command, position) => {
            const heading = command.group !== lastGroup ? command.group : null;
            lastGroup = command.group;
            return (
              <li key={command.id} role="presentation">
                {heading && <div className="palette-group">{heading}</div>}
                <button type="button" id={`cmd-${command.id}`} role="option" aria-selected={position === index} className={`palette-item${position === index ? " is-active" : ""}`} onMouseEnter={() => setIndex(position)} onClick={() => choose(command)} ref={(element) => { if (position === index) element?.scrollIntoView({ block: "nearest" }); }}>
                  <span className="palette-label">{command.label}</span>
                  {command.detail && <span className="palette-detail">{command.detail}</span>}
                </button>
              </li>
            );
          })}
        </ul>
      </div>
    </div>
  );
}

// --- Settings -----------------------------------------------------------------------------

const GIB = 1024 ** 3;

export function Settings() {
  const open = useStore((s) => s.settingsOpen);
  const theme = useStore((s) => s.theme);
  const basemap = useStore((s) => s.basemap);
  const pool = useStore((s) => s.pool);
  const version = useStore((s) => s.engineVersion);
  const dialog = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    if (open) dialog.current?.querySelector<HTMLElement>("select, button")?.focus();
  }, [open]);
  if (!open) return null;
  const close = () => setState({ settingsOpen: false });
  const budget = currentBudget();
  return (
    <div className="scrim" onMouseDown={(event) => event.target === event.currentTarget && close()}>
      <div className="dialog" role="dialog" aria-label="Settings" ref={dialog} onKeyDown={(event) => event.key === "Escape" && close()}>
        <header className="floating-head">
          <h2>Settings</h2>
          <button type="button" className="icon-btn" aria-label="Close" onClick={close}>
            <Icon name="close" />
          </button>
        </header>
        <div className="dialog-body">
          <div className="fields">
            <label className="field">
              <span>Theme</span>
              <select value={theme} onChange={(event) => setState({ theme: event.target.value as Theme })}>
                <option value="system">Same as the device</option>
                <option value="light">Light</option>
                <option value="dark">Dark</option>
              </select>
            </label>
            <label className="field">
              <span>Background map</span>
              <select value={basemap ?? ""} onChange={(event) => setState({ basemap: (event.target.value || null) as Basemap | null })}>
                <option value="">Matches the theme</option>
                <option value="positron">Light</option>
                <option value="dark">Dark</option>
                <option value="osm">OpenStreetMap</option>
              </select>
            </label>
            <MemoryLimit />
          </div>
          {pool && (
            <dl className="pairs">
              <dt>In use now</dt>
              <dd>
                {formatBytes(pool.usedBytes)} of {formatBytes(budget.totalBytes)}
              </dd>
              <dt>Engine workers</dt>
              <dd>{pool.workers.length}</dd>
              <dt>Processor cores</dt>
              <dd>{navigator.hardwareConcurrency || "unknown"}</dd>
            </dl>
          )}
          <div className="row-actions">
            <button
              type="button"
              className="btn"
              onClick={() => {
                engine().restart();
                close();
              }}
              title="Ends every engine worker and frees its memory. The dataset loads again on the next run."
            >
              Free memory now
            </button>
          </div>
          <p className="hint">Imported data is kept in this browser's private storage for this site and stays on this computer.{version ? ` Engine ${version}.` : ""}</p>
        </div>
      </div>
    </div>
  );
}

/** The memory limit: automatic from the probe, or any number of gigabytes the user types. */
function MemoryLimit() {
  const memoryLimit = useStore((s) => s.memoryLimit);
  useStore((s) => s.probeRevision);
  const [text, setText] = useState(() => (memoryLimit === null ? "" : String(Math.round((memoryLimit / GIB) * 100) / 100)));
  const [measuring, setMeasuring] = useState(false);
  const device = deviceMemoryGib();
  const probe = memoryProbe();
  const automatic = automaticMemoryLimit();
  const typed = text.trim() === "" ? null : Number(text.replace(",", "."));
  const invalid = typed !== null && !(Number.isFinite(typed) && typed >= 0.25);
  const cores = navigator.hardwareConcurrency || 2;
  const apply = (value: string) => {
    setText(value);
    const number = value.trim() === "" ? null : Number(value.replace(",", "."));
    if (number === null) setMemoryLimit(null);
    else if (Number.isFinite(number) && number >= 0.25) setMemoryLimit(Math.round(number * GIB));
  };
  return (
    <div className="field field-wide">
      <label htmlFor="memory-limit">Memory limit (GB)</label>
      <input id="memory-limit" type="text" inputMode="decimal" value={text} placeholder={`automatic: ${formatBytes(automatic)}`} aria-invalid={invalid} onChange={(event) => apply(event.target.value)} />
      {invalid && <small className="hint hint-error">A number of gigabytes, at least 0.25. Leave it empty for the automatic limit.</small>}
      <small className="hint">
        The most memory imports and analyses may use together. Jobs that would need more are refused before they start, or stopped without affecting the page.{" "}
        {device !== null ? `This browser reports ${device >= 8 ? "8 GB or more" : `${device} GB`} of device memory; browsers report at most 8 GB.` : "This browser does not report the device's memory."}{" "}
        {probe
          ? probe.stoppedBy === "target"
            ? `A test at start got the ${formatBytes(probe.committedBytes)} it asked for.`
            : `A test at start got ${formatBytes(probe.committedBytes)} of the ${formatBytes(probe.targetBytes)} it asked for${probe.stoppedBy === "slow" ? " before the system slowed down" : ""}, and the automatic limit follows that.`
          : "The memory test has not run yet."}{" "}
        On a computer with more memory type a higher number; there is no upper bound. One task holds at most {formatBytes(largestWorkerBytes())}, so a higher limit is used by more workers side by side: up to {Math.max(1, cores - 1)} on this computer's {cores} cores, each holding the loaded dataset.{largestWorkerBytes() > 4 * GIB ? " A limit above 4 GB runs the engine with 64-bit memory, which is a little slower." : ""}
      </small>
      <div className="row-actions">
        <button
          type="button"
          className="btn btn-quiet btn-small"
          disabled={measuring}
          onClick={async () => {
            setMeasuring(true);
            await measureMemory(true);
            setMeasuring(false);
          }}
        >
          {measuring ? "Testing" : "Test memory again"}
        </button>
      </div>
    </div>
  );
}

// --- Map overlays ---------------------------------------------------------------------------

const HIDDEN = /^_|^ref$/;

export function HoverCard() {
  const hover = useStore((s) => s.hoverInfo);
  if (!hover) return null;
  const entries = Object.entries(hover.props).filter(([key, value]) => !HIDDEN.test(key) && value !== null && value !== "" && typeof value !== "object").slice(0, 10);
  if (!entries.length) return null;
  const label = typeof hover.props._run_label === "string" ? hover.props._run_label : null;
  return (
    <div className="hover-card" style={{ left: hover.x + 14, top: hover.y + 14 }}>
      {label && <div className="hover-title">{label}</div>}
      <dl className="pairs">
        {entries.map(([key, value]) => (
          <div key={key} className="pair">
            <dt>{fieldLabel(key)}</dt>
            <dd>{typeof value === "boolean" ? (value ? "yes" : "no") : fmtValue(key, value)}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

export function AreaBanner() {
  const area = useStore((s) => s.area);
  useMapEdit();
  const target = clickTarget();
  const brush = useCellBrush();
  if (!area?.active && brush) {
    return (
      <div className="banner" role="status">
        <Icon name={brush.mode === "area" ? "area" : "pin"} />
        <span>{brush.mode === "area" ? "Drag a rectangle to paint every cell inside it." : "Click or drag to paint cells along the pointer."}</span>
        <button type="button" className="btn btn-quiet btn-small" onClick={() => setCellBrush(null)}>
          Done
        </button>
      </div>
    );
  }
  if (!area?.active && target) {
    return (
      <div className="banner" role="status">
        <Icon name="pin" />
        <span>{target.instruction}</span>
        <button type="button" className="btn btn-quiet btn-small" onClick={() => setClickTarget(null)}>
          Done
        </button>
      </div>
    );
  }
  if (!area?.active) return null;
  return (
    <div className="banner" role="status">
      <Icon name="area" />
      <span>Drag a rectangle over the area to import.</span>
      <button type="button" className="btn btn-quiet btn-small" onClick={() => setState({ area: { ...area, active: false } })}>
        Cancel
      </button>
    </div>
  );
}

export function useThemeAttribute() {
  const theme = useStore((s) => s.theme);
  useEffect(() => {
    const apply = () => document.documentElement.setAttribute("data-theme", resolvedTheme(theme));
    apply();
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    media.addEventListener("change", apply);
    return () => media.removeEventListener("change", apply);
  }, [theme]);
}
