//! The timetable side of a scenario: stored feeds and edits for the
//! `transit` and `feeds` changes, the base checks of the documents, and the
//! vehicle figures of a plan.

use std::collections::BTreeMap;

use netweevil_scenario::base::TransitBaseLookup;
use netweevil_scenario::compare::{Analysis, Indicator, IndicatorValue};
use netweevil_scenario::{ScenarioError, TransitLookup};
use netweevil_transit::GtfsScenario;
use netweevil_transit_edits::{FleetFigures, FleetOptions, Severity};
use netweevil_transit_network::{EditSource, EditUse, FeedSelection};
use serde_json::Value;

use crate::state::ApiState;
use crate::transit_edits::{apply_selection, scenario_edit};

type Result<T> = std::result::Result<T, ScenarioError>;

fn invalid(error: impl std::fmt::Display) -> ScenarioError {
    ScenarioError::invalid(error.to_string())
}

/// Feed sets, stored edits and GTFS editor scenarios of the workspace.
pub(super) struct Lookup<'a> {
    state: &'a ApiState,
}

impl<'a> Lookup<'a> {
    pub(super) fn new(state: &'a ApiState) -> Self {
        Self { state }
    }
}

impl TransitLookup for Lookup<'_> {
    fn feeds_of_set(&self, set: &str) -> Result<Vec<String>> {
        let transit = &self.state.workspace.transit;
        transit
            .store
            .feeds_of_set(set)
            .map_err(|error| invalid(format!("{error:#}")))?
            .ok_or_else(|| invalid(format!("no feed set '{set}'")))
    }

    fn edit_version(&self, edit_id: &str) -> Result<Option<u32>> {
        let store = &self.state.workspace.transit.edits.store;
        let versions = store
            .versions(edit_id)
            .map_err(|error| invalid(format!("{error:#}")))?;
        Ok(versions.last().copied())
    }

    fn scenario_edit(&self, document: &Value) -> Result<Value> {
        let workspace = &self.state.workspace;
        let scenario = match document {
            Value::String(id) => crate::gtfs_editor::read_scenario(&workspace.paths, id)
                .map_err(|error| invalid(error.into_parts().1))?,
            other => serde_json::from_value::<GtfsScenario>(other.clone())
                .map_err(|error| invalid(format!("GTFS editor scenario: {error}")))?,
        };
        let edit =
            scenario_edit(workspace, &scenario).map_err(|error| invalid(error.into_parts().1))?;
        serde_json::to_value(edit).map_err(ScenarioError::internal)
    }
}

/// What a document check compares the transit changes with.
pub(super) struct BaseLookup<'a> {
    state: &'a ApiState,
    /// Applies edits to the loaded feeds to find their problems. A save
    /// only stamps the document and does not.
    apply: bool,
}

impl<'a> BaseLookup<'a> {
    pub(super) fn new(state: &'a ApiState, apply: bool) -> Self {
        Self { state, apply }
    }
}

/// An entry of `edits` as the request takes it.
fn edit_use(entry: &Value) -> Option<EditUse> {
    serde_json::from_value(entry.clone()).ok()
}

impl TransitBaseLookup for BaseLookup<'_> {
    /// Of the loaded feed, or of the imported one when the feed is not
    /// loaded.
    fn feed_imported_at(&self, feed_id: &str) -> Option<String> {
        let workspace = &self.state.workspace;
        if let Some(feed) = workspace.runtime().and_then(|r| r.transit_feed(feed_id)) {
            return Some(feed.manifest.imported_at.clone());
        }
        let manifests = netweevil_feedstore::read_feed_manifests(&workspace.paths).ok()?;
        let manifest = manifests.into_iter().find(|m| m.feed_id == feed_id)?;
        Some(manifest.imported_at)
    }

    fn feeds_of_set(&self, set: &str) -> Option<Vec<String>> {
        Lookup::new(self.state).feeds_of_set(set).ok()
    }

    fn edit_version(&self, edit_id: &str) -> Option<u32> {
        Lookup::new(self.state).edit_version(edit_id).ok().flatten()
    }

    fn edit_feeds(&self, entry: &Value) -> Vec<String> {
        let Some(edit) = edit_use(entry) else {
            return Vec::new();
        };
        let base = match edit.source {
            EditSource::Stored { edit_id, version } => {
                let store = &self.state.workspace.transit.edits.store;
                match store.get(&edit_id, version) {
                    Ok(Some(edit)) => edit.base,
                    _ => return Vec::new(),
                }
            }
            EditSource::Inline(document) => {
                match serde_json::from_value::<netweevil_transit_edits::TransitEdit>(*document) {
                    Ok(edit) => edit.base,
                    Err(_) => return Vec::new(),
                }
            }
        };
        let mut feeds = base.feed_ids;
        if let Some(set) = &base.feed_set {
            feeds.extend(self.feeds_of_set(set).into_iter().flatten());
        }
        feeds
    }

    fn edit_problems(&self, entry: &Value) -> Vec<String> {
        if !self.apply {
            return Vec::new();
        }
        let Some(edit) = edit_use(entry) else {
            return vec!["not an edit reference or document".into()];
        };
        // An edit is applied to loaded feeds only: a feed that is not
        // loaded has its own issue.
        let runtime = self.state.workspace.runtime();
        let loaded = |feed_id: &String| {
            runtime
                .as_ref()
                .is_some_and(|runtime| runtime.transit_feed(feed_id).is_some())
        };
        let feeds = self.edit_feeds(entry);
        if feeds.is_empty() || !feeds.iter().all(loaded) {
            return Vec::new();
        }
        let selection = FeedSelection {
            edits: vec![edit],
            ..Default::default()
        };
        let edited = match apply_selection(self.state, &selection) {
            Ok(edited) => edited,
            Err(error) => return vec![error.into_parts().1],
        };
        let report = edited.report();
        let mut problems = report
            .edits
            .iter()
            .filter(|edit| edit.base_changed)
            .map(|edit| format!("the feeds of '{}' were imported again", edit.edit_id))
            .collect::<Vec<_>>();
        problems.extend(report.conflicts.iter().map(|c| c.message.clone()));
        problems.extend(
            report
                .issues
                .iter()
                .filter(|issue| issue.severity == Severity::Error)
                .map(|issue| issue.message.clone()),
        );
        problems
    }
}

// --- Vehicle figures ---------------------------------------------------------

/// The request of a transit analysis that the vehicle figures use: its feeds
/// with every edit, and the date of its time.
pub(super) fn fleet_selection(
    analysis: Analysis,
    body: &[u8],
) -> Option<(FeedSelection, Option<String>)> {
    let document = serde_json::from_slice::<Value>(body).ok()?;
    let (selection, date) = match analysis {
        Analysis::TransitRoute | Analysis::TransitDirections | Analysis::TransitServiceArea => {
            let datetime = &document["request"]["time"]["datetime"];
            (document.clone(), datetime.as_str().map(str::to_owned))
        }
        Analysis::TransitBatch => {
            let datetime = &document["requests"][0]["time"]["datetime"];
            (document.clone(), datetime.as_str().map(str::to_owned))
        }
        Analysis::LocationAllocation => {
            let modes = document["request"]["modes"].as_array()?;
            let mode = modes.iter().find(|mode| mode["type"] == "transit")?;
            (mode.clone(), mode["datetime"].as_str().map(str::to_owned))
        }
        _ => return None,
    };
    let selection = serde_json::from_value::<FeedSelection>(selection).ok()?;
    let date = date.and_then(|datetime| datetime.get(..10).map(str::to_owned));
    Some((selection, date))
}

/// Figures of the routes that the edits of one side touch.
pub(super) type RouteFigures = BTreeMap<(String, String), (FleetFigures, FleetFigures)>;

/// Before and after of each route that the edits of `selection` touch.
pub(super) fn route_figures(
    state: &ApiState,
    selection: &FeedSelection,
    date: Option<String>,
) -> std::result::Result<RouteFigures, String> {
    if selection.edits.is_empty() {
        return Ok(RouteFigures::new());
    }
    let edited = apply_selection(state, selection).map_err(|error| error.into_parts().1)?;
    let options = FleetOptions {
        date,
        ..Default::default()
    };
    let report = edited
        .fleet(&options)
        .map_err(|error| format!("{error:#}"))?;
    Ok(report
        .routes
        .into_iter()
        .map(|route| ((route.feed_id, route.route_id), (route.before, route.after)))
        .collect())
}

/// `vehicles_needed`, `service_km` and `vehicle_hours` of each side, over the
/// routes that any side changes: a route that a side does not change counts
/// as it is in the feed.
pub(super) fn fleet_indicators(
    baseline: &RouteFigures,
    scenarios: &[(&str, &RouteFigures)],
) -> Vec<Indicator> {
    let mut all = BTreeMap::<&(String, String), FleetFigures>::new();
    for figures in std::iter::once(baseline).chain(scenarios.iter().map(|(_, f)| *f)) {
        for (route, (before, _)) in figures {
            all.entry(route).or_insert(*before);
        }
    }
    let total = |side: &RouteFigures| {
        all.iter().fold([0.0; 3], |sum, (route, before)| {
            let figures = side.get(*route).map_or(before, |(_, after)| after);
            [
                sum[0] + figures.vehicle_count as f64,
                sum[1] + figures.vehicle_km,
                sum[2] + figures.vehicle_hours,
            ]
        })
    };
    let base = total(baseline);
    let sides = scenarios
        .iter()
        .map(|(id, side)| (*id, total(side)))
        .collect::<Vec<_>>();
    [
        ("vehicles_needed", "vehicles"),
        ("service_km", "km"),
        ("vehicle_hours", "h"),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (name, unit))| Indicator {
        name: name.into(),
        category: None,
        group: None,
        unit: unit.into(),
        better: String::new(),
        baseline: Some(base[index]),
        values: sides
            .iter()
            .map(|(id, value)| {
                let change = value[index] - base[index];
                IndicatorValue {
                    scenario: (*id).to_string(),
                    value: Some(value[index]),
                    change: Some(change),
                    change_percent: (base[index] != 0.0).then(|| 100.0 * change / base[index]),
                }
            })
            .collect(),
    })
    .collect()
}
