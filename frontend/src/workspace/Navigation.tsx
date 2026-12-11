import { useEffect, useRef, useState } from "react";
import { groups, search, type Entry, type Group } from "./catalog";

export function Brand() {
  return <span className="nw-brand">
    <svg aria-hidden="true" width="28" height="26" viewBox="0 0 28 26" fill="currentColor">
      <path d="M4 21 17 5l7 16" stroke="currentColor" strokeWidth="2" fill="none" />
      <circle cx="4" cy="21" r="4"/><circle cx="17" cy="5" r="4.5"/><circle cx="24" cy="21" r="4"/>
    </svg>
    <span>NetWeevil</span>
  </span>;
}

export function FindTool({onClick}: {onClick: () => void}) {
  return <button type="button" className="nw-find" onClick={onClick} aria-label="Find a tool" aria-keyshortcuts="Control+k Meta+k">
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true">
      <circle cx="10" cy="10" r="7"/><path d="m15 15 6 6"/>
    </svg>
    <span>Find a tool</span><kbd>{typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘ K" : "Ctrl K"}</kbd>
  </button>;
}

interface Props {
  entries: Entry[];
  actions?: Entry[];
  active: string;
  searching: boolean;
  onClose: () => void;
}

export function Navigation({entries, actions = [], active, searching, onClose}: Props) {
  const [group, setGroup] = useState<Group | null>(null);
  const selected = entries.find(e => e.id === active)?.group;
  const close = () => { setGroup(null); onClose(); };
  return <>
    <nav className="nw-nav" aria-label="Tools">
      {(Object.keys(groups) as Group[]).map(name =>
        <button type="button" key={name} onClick={() => setGroup(name)} aria-current={selected === name ? "true" : undefined}
          aria-expanded={group === name} aria-haspopup="dialog">
          <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinejoin="round" strokeLinecap="round" aria-hidden="true"><path d={groups[name]}/></svg>
          {name}
        </button>
      )}
    </nav>
    {(searching || group) && <Chooser key={searching ? "search" : group} group={searching ? null : group}
      entries={searching ? [...entries, ...actions] : entries.filter(e => e.group === group)} active={active} close={close} />}
  </>;
}

function Chooser({entries, active, group, close}: { entries: Entry[]; active: string; group: Group | null; close: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const matches = search(entries, query);
  useEffect(() => {
    const node = dialog.current!;
    node.showModal();
    return () => node.close();
  }, []);
  useEffect(() => {
    dialog.current?.querySelector('[aria-selected=true]')?.scrollIntoView({block: "nearest"});
  }, [index, query]);
  function choose(entry?: Entry) {
    if (!entry) return;
    dialog.current?.close();
    close();
    entry.run();
  }
  return <dialog className="nw-chooser" ref={dialog} aria-label={group ?? "Find a tool"} onCancel={close}
    onClick={e => { if (e.target === e.currentTarget) close(); }}>
    <div>
      <header>
        {group ? <h2>{group}</h2> :
          <input type="search" role="combobox" aria-label="Search" aria-controls="nw-matches" aria-expanded="true"
            aria-activedescendant={matches[index] ? "nw-" + matches[index].id : undefined}
            placeholder="Search analyses and actions" value={query} onChange={event => { setQuery(event.target.value); setIndex(0); }}
            onKeyDown={event => {
              if (event.key === "Enter") choose(matches[index]);
              else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
                setIndex(Math.max(0, Math.min(matches.length - 1, index + (event.key === "ArrowDown" ? 1 : -1))));
              } else return;
              event.preventDefault();
            }}/>}
        <button type="button" className="nw-close" aria-label="Close" onClick={close}>×</button>
      </header>
      <div id="nw-matches" role={group ? undefined : "listbox"} aria-label={group ?? "Search results"}>
        {matches.map((e,i) => <button key={e.id} id={"nw-" + e.id} type="button" role={group ? undefined : "option"}
          aria-selected={group ? undefined : i === index} aria-current={active === e.id ? "page" : undefined}
          onClick={() => choose(e)}>
          <strong>{e.label}</strong>{!group && <span>{e.description ? e.group : "Actions"}</span>}
          {e.description && <small>{e.description}</small>}
        </button>)}
        {!matches.length && <p role="status">No matches. Try a tool name or a task like “stops”.</p>}
      </div>
    </div>
  </dialog>;
}
