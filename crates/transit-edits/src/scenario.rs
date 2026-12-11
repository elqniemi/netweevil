//! Reads the documents of the GTFS editor, which build a feed of their own, as
//! edits.

use std::collections::HashMap;

use anyhow::{Context, Result};
use netweevil_transit::PreparedTransitRouter;
use netweevil_transit::editor::GtfsScenario;

use crate::days::Days;
use crate::document::{
    ChangeAction, EditBase, EditChange, EditLine, EditStop, HeadwayWindow, LineService, LineStop,
    RemoveTrips, Running, TransitEdit, TripSelection, is_id,
};

impl TransitEdit {
    /// The edit with the lines, stops and removed routes of a scenario. On the
    /// base feed of the scenario it gives the trips that building the scenario
    /// gives.
    ///
    /// A scenario uses a path only when it ends within a metre of its stops.
    /// `base` gives the places of the base stops for that; without it only the
    /// stops of the scenario are checked.
    pub fn from_scenario(
        scenario: &GtfsScenario,
        base: Option<&PreparedTransitRouter>,
    ) -> Result<Self> {
        let own = scenario
            .stops
            .iter()
            .map(|stop| (&stop.stop_id, [stop.lon, stop.lat]));
        let base = base.iter().flat_map(|base| &base.bundle().stops);
        let places = base
            .map(|stop| (&stop.stop_id, [stop.lon, stop.lat]))
            .chain(own)
            .collect::<HashMap<_, _>>();
        let meets = |point: Option<&[f64; 2]>, stop_id: &String| {
            let (Some(point), Some(place)) = (point, places.get(stop_id)) else {
                return true;
            };
            (point[0] - place[0]).abs() <= 1e-5 && (point[1] - place[1]).abs() <= 1e-5
        };
        let mut changes = Vec::new();
        if !scenario.removed_route_ids.is_empty() {
            changes.push(EditChange {
                id: Some("removed-routes".into()),
                label: None,
                action: ChangeAction::RemoveRoutes(RemoveTrips {
                    select: TripSelection {
                        route_ids: scenario.removed_route_ids.clone(),
                        ..TripSelection::default()
                    },
                }),
            });
        }
        for line in &scenario.lines {
            let before = std::iter::once(None).chain(line.stops.iter().map(Some));
            let stops = line
                .stops
                .iter()
                .zip(before)
                .map(|(stop, before)| LineStop {
                    stop_id: Some(stop.stop_id.clone()),
                    travel_s: stop.travel_s,
                    dwell_s: stop.dwell_s,
                    path: stop.path.clone().filter(|path| {
                        path.len() >= 2
                            && before.is_some_and(|before| meets(path.first(), &before.stop_id))
                            && meets(path.last(), &stop.stop_id)
                    }),
                    ..LineStop::default()
                });
            let services = line.services.iter().map(|service| LineService {
                days: Some(Days(service.days)),
                windows: service
                    .windows
                    .iter()
                    .map(|window| HeadwayWindow {
                        start: window.start.clone(),
                        end: window.end.clone(),
                        headway_min: f64::from(window.headway_min),
                    })
                    .collect(),
                departures: service.departures.clone(),
                ..LineService::default()
            });
            changes.push(EditChange::from(ChangeAction::AddLine(Box::new(
                EditLine {
                    line_id: line.line_id.clone(),
                    short_name: line.short_name.clone(),
                    long_name: line.long_name.clone(),
                    mode: line.mode,
                    color: line.color.clone(),
                    headsign: line.headsign.clone(),
                    stops: stops.collect(),
                    running: Running {
                        average_speed_kph: Some(line.average_speed_kph),
                        default_dwell_s: Some(line.default_dwell_s),
                        ..Running::default()
                    },
                    bidirectional: line.bidirectional,
                    services: services.collect(),
                    ..EditLine::default()
                },
            ))));
        }
        let edit = Self {
            schema_version: crate::TRANSIT_EDIT_SCHEMA_VERSION,
            edit_id: scenario
                .scenario_id
                .chars()
                .map(|c| {
                    if is_id(c.encode_utf8(&mut [0; 4])) {
                        c
                    } else {
                        '-'
                    }
                })
                .collect(),
            label: scenario.label.clone(),
            base: EditBase {
                feed_ids: scenario.base_feed_id.iter().cloned().collect(),
                ..EditBase::default()
            },
            stops: scenario
                .stops
                .iter()
                .map(|stop| EditStop {
                    stop_id: stop.stop_id.clone(),
                    name: stop.name.clone(),
                    lon: stop.lon,
                    lat: stop.lat,
                    binding: None,
                    fare_like_stop_id: None,
                })
                .collect(),
            changes,
            ..Self::default()
        };
        edit.validate()
            .with_context(|| format!("scenario '{}'", scenario.scenario_id))?;
        Ok(edit)
    }
}
