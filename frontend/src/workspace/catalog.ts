export const groups = {
  Routes: "M7.1 15.9 16.9 8.1 M8 18a3 3 0 1 1-6 0 3 3 0 1 1 6 0 M22 6a3 3 0 1 1-6 0 3 3 0 1 1 6 0",
  Reach: "M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0 M18 12a6 6 0 1 1-12 0 6 6 0 1 1 12 0 M13 12a1 1 0 1 1-2 0 1 1 0 1 1 2 0",
  Transit: "M5 6q0-4 4-4h6q4 0 4 4v9q0 3-3 3H8q-3 0-3-3z M5 11h14 M5 6h14 M8 18l-3 4 M16 18l3 4 M8 14.5h1 M15 14.5h1",
  Plan: "M4 5h16v16H4z M8 3v4 M16 3v4 M4 10h16 M9 15l2 2 4-4",
  Traffic: "M3 17v-5l2-2 2-6h10l2 6 2 2v5H3z M5 10h14 M5 17v3 M19 17v3 M6 14h2 M16 14h2",
  Explore: "M21 3 3 11l8 2 2 8z",
  Data: "M2 7l10-5 10 5-10 5z M2 12l10 5 10-5 M2 17l10 5 10-5",
};
export type Group = keyof typeof groups;
export type Entry = { id: string; label: string; description: string; group: Group; run: () => void };
const categories: Record<string, Group> = {
  route: "Routes", directions: "Routes", trip: "Routes", waypoints: "Routes", indoor_route: "Routes", door_to_door: "Routes",
  accessibility: "Reach", service_area: "Reach", service_area_sequence: "Reach", matrix: "Reach", od: "Reach",
  vrp: "Plan", location_allocation: "Plan", scenario_batch: "Plan",
  simulation: "Traffic", traffic: "Traffic", betweenness: "Traffic",
};
const guidance: Record<string, string> = {
  route: "Find a path between places, with optional stops.",
  directions: "Get turn-by-turn instructions for a journey.",
  trip: "Put stops in an efficient order.",
  od: "Calculate travel costs for specific origin and destination pairs.",
  matrix: "Compare every start with every destination.",
  accessibility: "Count destinations reachable within a time or distance limit.",
  service_area: "Map how far you can travel from a place.",
  service_area_sequence: "Compare how far you can travel at different times.",
  betweenness: "Find streets used by many shortest paths.",
  location_allocation: "Choose facility locations to serve demand.",
  vrp: "Assign jobs to vehicles and plan their stops.",
  cells: "Create and edit H3 hexagon layers.",
  scenario_batch: "Measure how closures or delays affect several journeys.",
  waypoints: "Plan a route through stops in a chosen order.",
  transit_route: "Combine walking, cycling or driving with public transport.",
  transit_directions: "See where to board, change and get off.",
  transit_service_area: "Map stops and streets reachable by transit.",
  transit_editor: "Draw a new transit line and test its timetable.",
  indoor_route: "Find a path between rooms or floors.",
  door_to_door: "Connect indoor paths to the street network.",
  simulation: "Watch traffic build up and inspect congestion.",
  traffic: "Close roads or change their speed for a limited time.",
  network: "Inspect streets, speeds, access rules and travel costs.",
  locate: "Find the nearest accessible streets to each point.",
  height: "Measure elevation at points or along a line.",
  h3_network: "Summarise the street network in each hexagon.",
  h3_aggregate: "Count points and total their values by hexagon.",
};
export function analyses<T extends { id: string; label: string; description: string }>(tools: readonly T[], select: (tool: T) => void): Entry[] {
  return tools.map(tool => ({
    ...tool, group: categories[tool.id] ?? (tool.id.startsWith("transit_") ? "Transit" : "Explore"),
    description: guidance[tool.id] ?? tool.description, run: () => select(tool),
  }));
}

export type Operation = { initialGroup?: "planner" | "all"; operationId?: string };
export function utilities(open: (op: Operation) => void, profiles: () => void, feeds: () => void, timetable: () => void): Entry[] {
  const operation = (group: Group, id: string, label: string, description: string): Entry =>
    ({ group, id, label, description, run: () => open({ operationId: id }) });
  return [
    { group: "Plan", id: "planner", label: "Scenario planner", description: "Compare changes to roads or transit with a baseline.", run: () => open({ initialGroup: "planner" }) },
    { group: "Data", id: "profiles", label: "Travel profiles", description: "Create and edit routing rules for each mode of travel.", run: profiles },
    { group: "Transit", id: "feeds", label: "Transit feeds", description: "Find GTFS feeds, link networks and check live updates.", run: feeds },
    { group: "Transit", id: "timetable", label: "Timetables", description: "Edit stops, lines, frequencies and variants.", run: timetable },
    operation("Routes", "matchTrace", "Match a GPS trace", "Align recorded points with the street network."),
    operation("Routes", "routeBarebonesBatch", "Route batch", "Calculate many routes in one request."),
    operation("Transit", "transitBatch", "Transit batch", "Calculate multiple transit journeys together."),
    operation("Plan", "demandDistribute", "Distribute demand", "Estimate trips between origins and destinations."),
    operation("Plan", "dispatch", "Dispatch", "Assign available vehicles to requests."),
    operation("Traffic", "compareSimulationCounts", "Compare traffic counts", "Check simulated flows against observations."),
    { group: "Explore", id: "operations", label: "All operations", description: "Search the API and run advanced requests.", run: () => open({ initialGroup: "all" }) },
  ];
}

// Include common names used outside the application as well as technical terms.
const aliases: Record<string, string> = {
  service_area: "isochrone isodistance coverage catchment",
  service_area_sequence: "isochrones departure times",
  location_allocation: "siting p-median p-center facilities coverage",
  vrp: "fleet deliveries vehicle routing problem",
  cells: "cell layers hex grid paint supply demand surge",
  locate: "snap match nearest road",
  route: "shortest path driving cycling walking",
  od: "origin destination pairs",
  transit_route: "train bus rail gtfs journey",
  data: "setup open stored data and imports dataset pbf",
  profiles: "create or edit travel profiles",
  timetable: "edit timetables",
};

export function search(entries: Entry[], query: string) {
  const term = query.toLowerCase().trim();
  const words = term.split(/\s+/);
  const rank = (e: Entry) => e.label.toLowerCase() === term ? 0 : e.label.toLowerCase().startsWith(term) ? 1 : 2;
  return entries.filter(e => {
    const text = [e.label, e.group, e.description, aliases[e.id], e.id.replaceAll("_", " ")].join(" ").toLowerCase();
    return words.every(w => text.includes(w));
  }).sort((a, b) => rank(a) - rank(b));
}
