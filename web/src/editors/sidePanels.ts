/**
 * The side panels that take the place of the tool panel: profiles, transit
 * feeds and timetables. One is open at a time: opening one closes the others.
 * Each host registers itself here, so the hosts do not import each other.
 */

interface SidePanel {
  isOpen(): boolean;
  close(): void;
}

const panels = new Map<string, SidePanel>();

/** Registers a panel; the returned function closes every other panel. */
export function sidePanel(name: string, panel: SidePanel): () => void {
  panels.set(name, panel);
  return () => {
    for (const [other, entry] of panels) if (other !== name && entry.isOpen()) entry.close();
  };
}

/** Whether any side panel is open. */
export function anySidePanelOpen(): boolean {
  for (const entry of panels.values()) if (entry.isOpen()) return true;
  return false;
}

/** Closes every side panel; the tool panel shows again. */
export function closeSidePanels(): void {
  for (const entry of panels.values()) if (entry.isOpen()) entry.close();
}
