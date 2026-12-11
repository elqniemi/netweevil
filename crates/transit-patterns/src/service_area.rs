//! Service areas on a pattern timetable: the stops that a departure reaches,
//! or that still reach a point by a deadline.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Result, bail};
use rayon::prelude::*;

use super::raptor::{Search, StopTime};
use super::router::{PatternTransitRouter, WalkSet};
use netweevil_transit::StreetTimeEstimator;
use netweevil_transit::internals::{
    STOPS_LIMIT_ADVICE, ensure_transit_service_area_output_room, geometry_point_count,
};
use netweevil_transit::{
    AccessMode, TransitCatchmentMode, TransitOutcome, TransitPoint, TransitServiceAreaRequest,
    TransitServiceAreaResult, TransitServiceAreaStop, TransitStop, TransitStreetAccessModel,
};

/// What one origin reaches.
struct Reached {
    skipped_diagnostic: Option<String>,
    stops: Vec<TransitServiceAreaStop>,
    /// Stops where a street isochrone continues, with the elapsed time.
    street_seeds: Vec<(TransitStop, u32)>,
}

impl PatternTransitRouter {
    /// See [`netweevil_transit::PreparedTransitRouter::execute_service_area_with_street_estimator`].
    pub fn execute_service_area_with_street_estimator(
        &self,
        request: &TransitServiceAreaRequest,
        street_estimator: Option<&dyn StreetTimeEstimator>,
    ) -> Result<TransitServiceAreaResult> {
        let isochrone = request.catchment_mode == TransitCatchmentMode::StreetIsochrone;
        if isochrone && street_estimator.is_none() {
            bail!("street_isochrone requires a loaded street-network service-area engine");
        }
        if request.returns.include_stop_segments {
            self.refuse("'returns.include_stop_segments' of a transit service area")?;
        }
        let mut network_request;
        let request = if isochrone {
            network_request = request.clone();
            network_request.modes.street_access = TransitStreetAccessModel::Network;
            &network_request
        } else {
            request
        };
        let walks = self.walks_for(&request.modes)?;
        let street_modes = if request.time.arrive_by {
            request.modes.validated_egress_modes()?
        } else {
            request.modes.validated_access_modes()?
        };
        let anchor_s = netweevil_transit::internals::request_time_seconds(
            &self.frame,
            &request.time.datetime,
        )?;
        let reached = request
            .origins
            .par_iter()
            .map(|origin| {
                self.reach(
                    request,
                    &walks,
                    &street_modes,
                    anchor_s,
                    origin,
                    street_estimator,
                )
            })
            .collect::<Result<Vec<_>>>()?;

        let mut result = TransitServiceAreaResult {
            analysis_id: request.analysis_id.clone(),
            catchment_mode: request.catchment_mode,
            time_context: self.frame.time_context(),
            outcome: TransitOutcome::Unreachable,
            origin_count: request.origins.len(),
            processed_origin_count: 0,
            skipped_origin_count: 0,
            max_travel_time_s: request.max_travel_time_s,
            stops: Vec::new(),
            stop_segments: Vec::new(),
            features: Vec::new(),
            diagnostics: Vec::new(),
            feeds: Vec::new(),
            realtime: None,
        };
        for (origin, reached) in request.origins.iter().zip(reached) {
            let features = match street_estimator.filter(|_| isochrone) {
                Some(estimator) => {
                    let seeds = reached
                        .street_seeds
                        .iter()
                        .map(|(stop, elapsed_s)| (stop, *elapsed_s))
                        .collect::<Vec<_>>();
                    estimator.street_isochrone(origin, &seeds, request)?
                }
                None => Vec::new(),
            };
            if let Some(diagnostic) = reached.skipped_diagnostic {
                result.diagnostics.push(diagnostic);
                if features.is_empty() {
                    result.skipped_origin_count += 1;
                    continue;
                }
            }
            result.processed_origin_count += 1;
            result.features.extend(features);
            for stop in reached.stops {
                ensure_transit_service_area_output_room(
                    result.stops.len(),
                    request.returns.max_stops,
                    "stops",
                    STOPS_LIMIT_ADVICE,
                )?;
                result.stops.push(stop);
            }
        }
        let geometry_points = result
            .features
            .iter()
            .filter_map(|feature| feature.geometry.as_ref())
            .map(geometry_point_count)
            .sum::<usize>();
        if geometry_points > request.returns.max_geometry_points {
            bail!(
                "transit service-area output has {} geometry points but returns.max_geometry_points is {}; reduce max_travel_time_s or raise returns.max_geometry_points",
                geometry_points,
                request.returns.max_geometry_points
            );
        }
        if result.processed_origin_count > 0 {
            result.outcome = TransitOutcome::Scheduled;
        }
        result
            .diagnostics
            .extend(self.frame.import_diagnostics.iter().cloned());
        Ok(result)
    }

    fn reach(
        &self,
        request: &TransitServiceAreaRequest,
        walks: &WalkSet,
        street_modes: &[AccessMode],
        anchor_s: u32,
        origin: &TransitPoint,
        street_estimator: Option<&dyn StreetTimeEstimator>,
    ) -> Result<Reached> {
        let arrive_by = request.time.arrive_by;
        let candidates = self.street_candidates(
            origin,
            street_modes,
            &request.modes,
            arrive_by,
            street_estimator,
        );
        if candidates.is_empty() {
            let max_distance_m = street_modes
                .iter()
                .map(|mode| {
                    if arrive_by {
                        mode.max_egress_distance_m(&request.modes)
                    } else {
                        mode.max_access_distance_m(&request.modes)
                    }
                })
                .fold(0.0_f64, f64::max);
            return Ok(Reached {
                skipped_diagnostic: Some(format!(
                    "origin '{}' had no transit stop within {:.0} m for {} modes {:?}",
                    origin.id,
                    max_distance_m,
                    if arrive_by { "egress" } else { "access" },
                    street_modes
                        .iter()
                        .map(|mode| mode.label())
                        .collect::<Vec<_>>()
                )),
                stops: Vec::new(),
                street_seeds: Vec::new(),
            });
        }
        let times = candidates
            .iter()
            .map(|candidate| (candidate.stop_index, candidate.time_s))
            .collect::<Vec<_>>();
        let window_s = request.time.search_window_s;
        let mut reached = Vec::new();
        self.with_scratch(|scratch| {
            if arrive_by {
                let floor_s = anchor_s.saturating_sub(request.max_travel_time_s);
                let start_s = anchor_s.saturating_sub(window_s);
                Search::new(&self.timetable, &request.modes, walks, floor_s, anchor_s)
                    .latest_departure(
                        scratch,
                        &[],
                        &times,
                        anchor_s,
                        start_s,
                        floor_s,
                        Some(&mut reached),
                    )
            } else {
                let limit_s = anchor_s.saturating_add(request.max_travel_time_s);
                let end_s = anchor_s.saturating_add(window_s);
                Search::new(&self.timetable, &request.modes, walks, anchor_s, limit_s)
                    .earliest_arrival(
                        scratch,
                        &times,
                        &[],
                        anchor_s,
                        end_s,
                        limit_s,
                        Some(&mut reached),
                    )
            }
        })?;
        let elapsed = |time_s: u32| {
            if arrive_by {
                anchor_s.saturating_sub(time_s)
            } else {
                time_s.saturating_sub(anchor_s)
            }
        };
        reached.retain(|stop| elapsed(stop.time_s) <= request.max_travel_time_s);

        let mut street_seeds = Vec::new();
        if request.catchment_mode == TransitCatchmentMode::StreetIsochrone {
            let mut seeds = BTreeMap::<u32, u32>::new();
            for stop in &reached {
                // Depart-after isochrones continue where a vehicle stops;
                // arrive-by ones also where a walk to a vehicle starts.
                if stop.boardings > 0 && (stop.vehicle || arrive_by) {
                    let elapsed_s = elapsed(stop.time_s);
                    seeds
                        .entry(stop.stop)
                        .and_modify(|known| *known = (*known).min(elapsed_s))
                        .or_insert(elapsed_s);
                }
            }
            street_seeds = seeds
                .into_iter()
                .map(|(stop, elapsed_s)| (self.timetable.stop(stop), elapsed_s))
                .collect();
        }

        let mut stops = Vec::new();
        if request.returns.include_stops {
            let modes = candidates
                .iter()
                .map(|candidate| (candidate.stop_index, candidate.mode))
                .collect::<HashMap<_, _>>();
            let mut best = BTreeMap::<u32, StopTime>::new();
            for stop in reached {
                let key = |stop: &StopTime| (elapsed(stop.time_s), stop.boardings);
                best.entry(stop.stop)
                    .and_modify(|known| {
                        if key(&stop) < key(known) {
                            *known = stop;
                        }
                    })
                    .or_insert(stop);
            }
            for (index, reached) in best {
                ensure_transit_service_area_output_room(
                    stops.len(),
                    request.returns.max_stops,
                    "stops",
                    STOPS_LIMIT_ADVICE,
                )?;
                let [lon, lat] = self.timetable.stop_points[index as usize];
                stops.push(TransitServiceAreaStop {
                    origin_id: origin.id.clone(),
                    stop_id: self.timetable.stop_ids.get(index).to_string(),
                    stop_name: self.timetable.stop_names.get(index).to_string(),
                    lon,
                    lat,
                    arrival_s: reached.time_s,
                    travel_time_s: elapsed(reached.time_s),
                    boarding_count: reached.boardings,
                    access_mode: modes.get(&reached.street_stop).copied(),
                    feed_id: None,
                });
            }
        }
        Ok(Reached {
            skipped_diagnostic: None,
            stops,
            street_seeds,
        })
    }
}
