//! Service alerts and the legs they are about.

use std::collections::{BTreeSet, HashSet};

use netweevil_transit::{
    DETAIL_NONE, TransitAlert, TransitBundle, TransitLeg, TransitLegType, TransitMode,
};

use super::proto::{Alert, TimeRange, Translation};
use crate::overlay::RunLookup;

const CAUSES: [&str; 12] = [
    "other_cause",
    "technical_problem",
    "strike",
    "demonstration",
    "accident",
    "holiday",
    "weather",
    "maintenance",
    "construction",
    "police_activity",
    "medical_emergency",
    "special_event",
];
const EFFECTS: [&str; 11] = [
    "no_service",
    "reduced_service",
    "significant_delays",
    "detour",
    "additional_service",
    "modified_service",
    "other_effect",
    "unknown_effect",
    "stop_moved",
    "no_effect",
    "accessibility_issue",
];

#[derive(Debug)]
pub(crate) struct SnapshotAlert {
    record: TransitAlert,
    periods: Vec<TimeRange>,
    selectors: Vec<Selector>,
}

/// What an alert is about. All given parts must hold.
#[derive(Debug)]
struct Selector {
    /// Routes of the agency.
    agency: Option<HashSet<u32>>,
    route_id: Option<String>,
    mode: Option<TransitMode>,
    trip_id: Option<String>,
    start_date: Option<String>,
    direction: Option<u32>,
    /// The stop, or the stops of the station.
    stop_ids: Option<BTreeSet<String>>,
}

fn text(translations: &[Translation]) -> Option<String> {
    // The text without a language is the one for everybody.
    translations
        .iter()
        .find(|text| text.language.is_none())
        .or_else(|| translations.first())
        .map(|text| text.text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

impl SnapshotAlert {
    pub(crate) fn new(id: &str, alert: &Alert, lookup: &RunLookup) -> Self {
        let bundle = lookup.router().bundle();
        let details = lookup.details();
        let name = |names: &[&str], number: Option<u64>| {
            let number = usize::try_from(number?).ok()?;
            names.get(number).map(|name| (*name).to_owned())
        };
        let selectors = alert
            .informed
            .iter()
            .map(|informed| {
                let trip = informed.trip.as_ref();
                let stop_ids = informed.stop_id.as_ref().map(|stop_id| {
                    let mut stop_ids = BTreeSet::from([stop_id.clone()]);
                    if let Some(station) =
                        details.stations.iter().position(|s| &s.stop_id == stop_id)
                    {
                        stop_ids.extend(
                            details
                                .stops
                                .iter()
                                .zip(&bundle.stops)
                                .filter(|(detail, _)| detail.station == station as u32)
                                .map(|(_, stop)| stop.stop_id.clone()),
                        );
                    }
                    stop_ids
                });
                Selector {
                    agency: informed
                        .agency_id
                        .as_deref()
                        .map(|agency_id| agency_routes(bundle, agency_id)),
                    route_id: informed
                        .route_id
                        .clone()
                        .or_else(|| trip.and_then(|trip| trip.route_id.clone())),
                    mode: informed
                        .route_type
                        .map(|kind| TransitMode::from_gtfs_route_type(&kind.to_string())),
                    trip_id: trip.and_then(|trip| trip.trip_id.clone()),
                    start_date: trip.and_then(|trip| trip.start_date.clone()),
                    direction: informed
                        .direction_id
                        .or_else(|| trip.and_then(|trip| trip.direction_id)),
                    stop_ids,
                }
            })
            .collect();
        Self {
            record: TransitAlert {
                feed_id: bundle.feed_id.clone(),
                alert_id: id.split('\u{0}').next().unwrap_or_default().to_owned(),
                header: text(&alert.header),
                description: text(&alert.description),
                url: text(&alert.url),
                cause: name(&CAUSES, alert.cause.checked_sub(2)),
                effect: name(&EFFECTS, alert.effect.checked_sub(1)),
                leg_indexes: Vec::new(),
            },
            periods: if alert.impact_periods.is_empty() {
                alert.active_periods.clone()
            } else {
                alert.impact_periods.clone()
            },
            selectors,
        }
    }

    fn holds_between(&self, from_unix_s: i64, to_unix_s: i64) -> bool {
        self.periods.is_empty()
            || self.periods.iter().any(|period| {
                period.start.is_none_or(|start| start as i64 <= to_unix_s)
                    && period.end.is_none_or(|end| end as i64 >= from_unix_s)
            })
    }

    /// The alert with the legs of a journey it is about.
    pub(crate) fn for_legs<'l>(
        &self,
        lookup: &RunLookup,
        origin_unix_s: i64,
        legs: impl Iterator<Item = (usize, &'l TransitLeg)>,
    ) -> Option<TransitAlert> {
        let leg_indexes = legs
            .filter(|(_, leg)| {
                self.holds_between(
                    origin_unix_s + i64::from(leg.departure_s),
                    origin_unix_s + i64::from(leg.arrival_s),
                ) && self
                    .selectors
                    .iter()
                    .any(|selector| selector.covers(lookup, leg))
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        (!leg_indexes.is_empty()).then(|| TransitAlert {
            leg_indexes,
            ..self.record.clone()
        })
    }
}

fn agency_routes(bundle: &TransitBundle, agency_id: &str) -> HashSet<u32> {
    let Some(fares) = bundle.fares.as_ref() else {
        return HashSet::new();
    };
    // `agency_id` may be left out of a feed with one agency.
    if fares.agencies.len() <= 1 {
        return (0..bundle.routes.len() as u32).collect();
    }
    let Some(agency) = fares.agencies.iter().position(|id| id == agency_id) else {
        return HashSet::new();
    };
    fares
        .route_agency
        .iter()
        .enumerate()
        .filter(|(_, own)| **own == agency as u32)
        .map(|(route, _)| route as u32)
        .collect()
}

impl Selector {
    fn covers(&self, lookup: &RunLookup, leg: &TransitLeg) -> bool {
        // Riders wait, change and alight at the two ends of a ride.
        if let Some(stop_ids) = &self.stop_ids
            && !stop_ids.contains(&leg.from_id)
            && !stop_ids.contains(&leg.to_id)
        {
            return false;
        }
        if leg.leg_type != TransitLegType::Transit {
            return false;
        }
        let bundle = lookup.router().bundle();
        let trip = leg.trip_id.as_deref().and_then(|trip| lookup.trip(trip));
        let route = trip
            .map(|trip| bundle.trips[trip as usize].route_index)
            .or_else(|| {
                let routes = &bundle.routes;
                let route_id = leg.route_id.as_ref()?;
                Some(
                    routes
                        .iter()
                        .position(|route| &route.route_id == route_id)? as u32,
                )
            });
        let date = || {
            let run = leg.run_index?;
            let date = lookup
                .runs(trip?)
                .find(|candidate| candidate.run == run)?
                .date;
            bundle.service_dates.get(date as usize)
        };
        let direction = || {
            let direction = lookup.detail(trip?).direction;
            (direction != DETAIL_NONE).then_some(direction)
        };
        self.route_id
            .as_ref()
            .is_none_or(|route_id| leg.route_id.as_ref() == Some(route_id))
            && self.mode.is_none_or(|mode| leg.mode == Some(mode))
            && self
                .trip_id
                .as_ref()
                .is_none_or(|trip_id| leg.trip_id.as_ref() == Some(trip_id))
            && self
                .agency
                .as_ref()
                .is_none_or(|routes| route.is_some_and(|route| routes.contains(&route)))
            && self
                .direction
                .is_none_or(|wanted| direction() == Some(wanted))
            && self
                .start_date
                .as_ref()
                .is_none_or(|wanted| date().is_some_and(|date| &date.replace('-', "") == wanted))
    }
}
