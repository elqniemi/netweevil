import { GROUP_LABELS, TOOLS } from "../tools/registry";
import { setState, useStore } from "../state/store";
import { closeProfiles, openProfiles, useProfilesOpen } from "../editors/profile/host";
import { closeTimetable, openTimetable, useTimetableOpen } from "../editors/timetable/host";

export function Rail() {
  const tool = useStore((s) => s.tool);
  const setupOpen = useStore((s) => s.setupOpen);
  const service = useStore((s) => s.service);
  const profilesOpen = useProfilesOpen();
  const timetableOpen = useTimetableOpen();
  const groups = Array.from(new Set(TOOLS.map((t) => t.group)));
  return (
    <nav className="rail" aria-label="Analyses">
      <div className="rail-groups">
        {groups.map((group) => (
          <div className="rail-group" key={group}>
            <div className="rail-group-label">{GROUP_LABELS[group]}</div>
            {TOOLS.filter((t) => t.group === group).map((t) => (
              <button
                key={t.id}
                type="button"
                className={`rail-item${t.id === tool ? " is-active" : ""}`}
                aria-current={t.id === tool ? "page" : undefined}
                onClick={() => {
                  closeProfiles();
                  setState({ tool: t.id, hoverInfo: null });
                }}
                title={t.description}
              >
                {t.label}
              </button>
            ))}
          </div>
        ))}
      </div>
      <div className="rail-foot">
        <button type="button" className={`rail-setup${timetableOpen ? " is-active" : ""}`} onClick={() => (timetableOpen ? closeTimetable() : (closeProfiles(), openTimetable({ kind: "list" })))} title="Change timetables: new lines, frequencies, stops, variants" aria-pressed={timetableOpen}>
          Timetables
        </button>
        <button type="button" className={`rail-setup${profilesOpen ? " is-active" : ""}`} onClick={() => (profilesOpen ? closeProfiles() : (closeTimetable(), openProfiles()))} title="Create and change routing profiles" aria-pressed={profilesOpen}>
          Profiles
        </button>
        <button
          type="button"
          className={`rail-setup${setupOpen ? " is-active" : ""}${!service ? " is-attention" : ""}`}
          onClick={() => setState({ setupOpen: !setupOpen })}
          title="Street networks, routing profiles, transit feeds and where they are saved"
          aria-pressed={setupOpen}
        >
          Setup
        </button>
      </div>
    </nav>
  );
}
