//! Cost layers of transit modes.
//!
//! One stop-level search runs per candidate site (they are the smaller
//! side): an arrive-by sweep when demand travels to the facility, a
//! depart-after sweep otherwise. Each gives the travel time between the
//! site and every stop within the cutoff, the walk or ride at the site's
//! end included. The demand end is a straight-line access leg at the
//! mode's speed, as the transit router estimates access without a street
//! oracle: a pair's time is the best stop time plus the access leg.
//!
//! Only journeys that board a vehicle count. A stop the site reaches on
//! foot alone would join demand and site by a straight-line walk, which
//! is the street modes' business and would undercut their network times.

use anyhow::{Context, Result, bail, ensure};
use netweevil_facility::CostMatrix;
use netweevil_transit::{
    AccessMode, PreparedTransitRouter, TransitCatchmentMode, TransitModeOptions, TransitPoint,
    TransitQueryTime, TransitServiceAreaRequest, TransitServiceAreaReturnOptions,
    TransitStreetAccessModel,
};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use time::{Duration, OffsetDateTime, PrimitiveDateTime};

use crate::request::{Direction, Impedance, TimeWindow, TransitFare, WindowAggregate};
use crate::resolve::ResolvedPoint;
use crate::result::ModeReport;

/// Candidate sites per service-area request; bounds the stop rows held as
/// strings at once.
const SITE_CHUNK: usize = 64;

/// Most samples of a time window.
const MAX_WINDOW_SAMPLES: usize = 24;

pub(crate) struct TransitMode<'a> {
    pub(crate) datetime: &'a str,
    pub(crate) search_window_s: Option<u32>,
    pub(crate) window: Option<TimeWindow>,
    pub(crate) modes: &'a TransitModeOptions,
    pub(crate) cutoff_s: f64,
    pub(crate) impedance: Impedance,
    pub(crate) fare: Option<TransitFare>,
    pub(crate) value_of_time_per_hour: Option<f64>,
}

fn haversine_m(lon_a: f64, lat_a: f64, lon_b: f64, lat_b: f64) -> f64 {
    let (lat1, lat2) = (lat_a.to_radians(), lat_b.to_radians());
    let dlat = (lat_b - lat_a).to_radians();
    let dlon = (lon_b - lon_a).to_radians();
    let a = (dlat / 2.0).sin().powi(2) + lat1.cos() * lat2.cos() * (dlon / 2.0).sin().powi(2);
    2.0 * 6_371_000.0 * a.sqrt().asin()
}

/// The transit router's straight-line leg time.
fn seconds_for_distance(distance_m: f64, speed_kph: f64) -> u32 {
    if speed_kph <= 0.0 {
        return u32::MAX / 4;
    }
    if distance_m == 0.0 {
        return 0;
    }
    ((distance_m / (speed_kph * 1000.0 / 3600.0)).ceil() as u32).max(1)
}

/// `datetime` shifted by `seconds`, in the form it was given.
fn shifted(datetime: &str, seconds: i64) -> Result<String> {
    if seconds == 0 {
        return Ok(datetime.to_string());
    }
    if let Ok(parsed) = OffsetDateTime::parse(datetime, &Rfc3339) {
        return Ok((parsed + Duration::seconds(seconds)).format(&Rfc3339)?);
    }
    let with_seconds = format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]");
    let parsed = PrimitiveDateTime::parse(datetime, with_seconds)
        .or_else(|_| {
            PrimitiveDateTime::parse(
                datetime,
                format_description!("[year]-[month]-[day]T[hour]:[minute]"),
            )
        })
        .with_context(|| {
            format!(
                "a time window needs datetime as YYYY-MM-DDTHH:MM:SS or RFC 3339, got '{datetime}'"
            )
        })?;
    Ok((parsed + Duration::seconds(seconds)).format(with_seconds)?)
}

/// Demand points within reach of each stop, with their access seconds.
struct StopAccess {
    offsets: Vec<u32>,
    demand: Vec<u32>,
    seconds: Vec<u32>,
}

fn stop_access(
    router: &PreparedTransitRouter,
    demand: &[ResolvedPoint],
    legs: &[(f64, f64)],
) -> StopAccess {
    let stops = &router.bundle().stops;
    let reach_m = legs.iter().map(|leg| leg.1).fold(0.0_f64, f64::max);
    // Grid of stops in cells at least as wide as the reach everywhere:
    // the longitude step is sized at the highest latitude in use.
    let cell_lat = (reach_m / 111_320.0).max(1e-5) * 1.001;
    let max_lat = stops
        .iter()
        .map(|stop| stop.lat.abs())
        .chain(demand.iter().map(|point| point.lat.abs()))
        .fold(0.0_f64, f64::max);
    let cell_lon = cell_lat / max_lat.to_radians().cos().max(0.01);
    let key = |lon: f64, lat: f64| -> (i32, i32) {
        (
            (lon / cell_lon).floor() as i32,
            (lat / cell_lat).floor() as i32,
        )
    };
    let mut grid = FxHashMap::<(i32, i32), Vec<u32>>::default();
    for (index, stop) in stops.iter().enumerate() {
        grid.entry(key(stop.lon, stop.lat))
            .or_default()
            .push(index as u32);
    }
    let pairs = demand
        .par_iter()
        .enumerate()
        .flat_map_iter(|(index, point)| {
            let (column, row) = key(point.lon, point.lat);
            let mut near = Vec::new();
            for row in row - 1..=row + 1 {
                for column in column - 1..=column + 1 {
                    for &stop in grid.get(&(column, row)).into_iter().flatten() {
                        let at = &stops[stop as usize];
                        let distance = haversine_m(point.lon, point.lat, at.lon, at.lat);
                        let seconds = legs
                            .iter()
                            .filter(|leg| distance <= leg.1)
                            .map(|leg| seconds_for_distance(distance, leg.0))
                            .min();
                        if let Some(seconds) = seconds {
                            near.push((stop, index as u32, seconds));
                        }
                    }
                }
            }
            near
        })
        .collect::<Vec<_>>();
    let mut offsets = vec![0_u32; stops.len() + 1];
    for &(stop, _, _) in &pairs {
        offsets[stop as usize + 1] += 1;
    }
    for stop in 0..stops.len() {
        offsets[stop + 1] += offsets[stop];
    }
    let mut next = offsets.clone();
    let mut by_stop_demand = vec![0_u32; pairs.len()];
    let mut by_stop_seconds = vec![0_u32; pairs.len()];
    for (stop, point, seconds) in pairs {
        let slot = &mut next[stop as usize];
        by_stop_demand[*slot as usize] = point;
        by_stop_seconds[*slot as usize] = seconds;
        *slot += 1;
    }
    StopAccess {
        offsets,
        demand: by_stop_demand,
        seconds: by_stop_seconds,
    }
}

/// `(stop, travel time, boardings)` per candidate for one deadline or
/// departure.
fn stop_times(
    router: &PreparedTransitRouter,
    candidates: &[ResolvedPoint],
    direction: Direction,
    mode: &TransitMode<'_>,
    datetime: String,
    stop_index: &FxHashMap<&str, u32>,
) -> Result<Vec<Vec<(u32, u32, u8)>>> {
    let mut time = TransitQueryTime {
        datetime,
        arrive_by: direction == Direction::ToFacility,
        search_window_s: 0,
    };
    time.search_window_s = mode
        .search_window_s
        .unwrap_or_else(|| (mode.cutoff_s.ceil() as u32).max(3600));
    let mut lists = vec![Vec::new(); candidates.len()];
    for (chunk_index, chunk) in candidates.chunks(SITE_CHUNK).enumerate() {
        let base = chunk_index * SITE_CHUNK;
        let request = TransitServiceAreaRequest {
            analysis_id: "location-allocation".into(),
            catchment_mode: TransitCatchmentMode::Stops,
            origins: chunk
                .iter()
                .enumerate()
                .map(|(index, point)| TransitPoint {
                    id: (base + index).to_string(),
                    lon: point.lon,
                    lat: point.lat,
                    site_id: None,
                    level: None,
                    poi: None,
                    space: None,
                    z: None,
                })
                .collect(),
            time: time.clone(),
            modes: mode.modes.clone(),
            max_travel_time_s: mode.cutoff_s.floor() as u32,
            returns: TransitServiceAreaReturnOptions {
                include_stops: true,
                include_stop_segments: false,
                include_geometry: false,
                max_stops: usize::MAX,
                max_stop_segments: 0,
                max_geometry_points: 0,
            },
        };
        let result = router.execute_service_area(&request)?;
        for stop in result.stops {
            let site: usize = stop.origin_id.parse().context("service area origin id")?;
            let index = *stop_index
                .get(stop.stop_id.as_str())
                .context("service area stop is not in the feed")?;
            lists[site].push((index, stop.travel_time_s, stop.boarding_count));
        }
    }
    Ok(lists)
}

/// Demand-to-candidate costs of one transit mode.
pub(crate) fn transit_layer(
    router: &PreparedTransitRouter,
    demand: &[ResolvedPoint],
    candidates: &[ResolvedPoint],
    direction: Direction,
    mode: &TransitMode<'_>,
    report: &mut ModeReport,
) -> Result<CostMatrix> {
    ensure!(
        mode.modes.street_access == TransitStreetAccessModel::StraightLine,
        "transit modes of a location-allocation use straight-line street access"
    );
    let seconds_per_money = match mode.impedance {
        Impedance::Generalized => {
            let value = mode
                .value_of_time_per_hour
                .context("a generalized impedance needs value_of_time_per_hour")?;
            ensure!(value > 0.0, "value_of_time_per_hour must be positive");
            3600.0 / value
        }
        _ => 0.0,
    };
    if matches!(mode.impedance, Impedance::Money | Impedance::Generalized) && mode.fare.is_none() {
        bail!("a money or generalized impedance on a transit mode needs a fare");
    }
    let samples = match mode.window {
        None => vec![mode.datetime.to_string()],
        Some(window) => {
            ensure!(
                (1..=MAX_WINDOW_SAMPLES).contains(&window.count),
                "a time window has 1 to {MAX_WINDOW_SAMPLES} samples"
            );
            (0..window.count)
                .map(|sample| shifted(mode.datetime, sample as i64 * i64::from(window.step_s)))
                .collect::<Result<_>>()?
        }
    };
    let mean = mode
        .window
        .is_some_and(|window| window.aggregate == WindowAggregate::Mean);

    // The demand end of a trip is its access leg when demand travels to
    // the facility, its egress leg otherwise.
    let legs: Vec<(f64, f64)> = if direction == Direction::ToFacility {
        mode.modes
            .validated_access_modes()?
            .into_iter()
            .map(|leg: AccessMode| {
                (
                    leg.speed_kph(mode.modes),
                    leg.max_access_distance_m(mode.modes),
                )
            })
            .collect()
    } else {
        mode.modes
            .validated_egress_modes()?
            .into_iter()
            .map(|leg: AccessMode| {
                (
                    leg.speed_kph(mode.modes),
                    leg.max_egress_distance_m(mode.modes),
                )
            })
            .collect()
    };
    let access = stop_access(router, demand, &legs);
    let stops = &router.bundle().stops;
    let stop_index = stops
        .iter()
        .enumerate()
        .map(|(index, stop)| (stop.stop_id.as_str(), index as u32))
        .collect::<FxHashMap<_, _>>();
    let sample_lists = samples
        .into_iter()
        .map(|datetime| stop_times(router, candidates, direction, mode, datetime, &stop_index))
        .collect::<Result<Vec<_>>>()?;
    report.stop_rows = Some(
        sample_lists
            .iter()
            .flat_map(|lists| lists.iter().map(Vec::len))
            .sum(),
    );

    struct Scratch {
        best: Vec<u32>,
        boardings: Vec<u8>,
        sum: Vec<u64>,
        count: Vec<u16>,
        sample: Vec<u32>,
        touched: Vec<u32>,
        sample_touched: Vec<u32>,
    }
    let cutoff = mode.cutoff_s;
    let sample_count = sample_lists.len() as u16;
    // Per candidate: `(demand, seconds, boardings)` within the cutoff.
    let columns = (0..candidates.len())
        .into_par_iter()
        .map_init(
            || Scratch {
                best: vec![u32::MAX; demand.len()],
                boardings: vec![0; demand.len()],
                sum: if mean {
                    vec![0; demand.len()]
                } else {
                    Vec::new()
                },
                count: if mean {
                    vec![0; demand.len()]
                } else {
                    Vec::new()
                },
                sample: if mean {
                    vec![u32::MAX; demand.len()]
                } else {
                    Vec::new()
                },
                touched: Vec::new(),
                sample_touched: Vec::new(),
            },
            |scratch, candidate| {
                for lists in &sample_lists {
                    for &(stop, travel_s, boardings) in &lists[candidate] {
                        if boardings == 0 {
                            continue;
                        }
                        let range = access.offsets[stop as usize] as usize
                            ..access.offsets[stop as usize + 1] as usize;
                        for (&point, &access_s) in access.demand[range.clone()]
                            .iter()
                            .zip(&access.seconds[range])
                        {
                            let total = travel_s.saturating_add(access_s);
                            if f64::from(total) > cutoff {
                                continue;
                            }
                            let point = point as usize;
                            if mean {
                                if scratch.sample[point] == u32::MAX {
                                    scratch.sample_touched.push(point as u32);
                                }
                                scratch.sample[point] = scratch.sample[point].min(total);
                            }
                            if total < scratch.best[point] {
                                if scratch.best[point] == u32::MAX {
                                    scratch.touched.push(point as u32);
                                }
                                scratch.best[point] = total;
                                scratch.boardings[point] = boardings;
                            }
                        }
                    }
                    if mean {
                        for &point in &scratch.sample_touched {
                            let point = point as usize;
                            scratch.sum[point] += u64::from(scratch.sample[point]);
                            scratch.count[point] += 1;
                            scratch.sample[point] = u32::MAX;
                        }
                        scratch.sample_touched.clear();
                    }
                }
                let mut column = Vec::with_capacity(scratch.touched.len());
                for &point in &scratch.touched {
                    let at = point as usize;
                    let seconds = if mean {
                        (scratch.count[at] == sample_count)
                            .then(|| scratch.sum[at] as f32 / f32::from(sample_count))
                    } else {
                        Some(scratch.best[at] as f32)
                    };
                    if let Some(seconds) = seconds {
                        column.push((point, seconds, scratch.boardings[at]));
                    }
                    scratch.best[at] = u32::MAX;
                    if mean {
                        scratch.sum[at] = 0;
                        scratch.count[at] = 0;
                    }
                }
                scratch.touched.clear();
                column
            },
        )
        .collect::<Vec<_>>();

    // Columns by candidate to rows by demand; rows come out sorted by
    // candidate.
    let mut offsets = vec![0_usize; demand.len() + 1];
    for column in &columns {
        for &(point, _, _) in column {
            offsets[point as usize + 1] += 1;
        }
    }
    for point in 0..demand.len() {
        offsets[point + 1] += offsets[point];
    }
    let pairs = offsets[demand.len()];
    let mut next = offsets.clone();
    let mut row_candidates = vec![0_u32; pairs];
    let mut time_s = vec![0_f32; pairs];
    for (candidate, column) in columns.iter().enumerate() {
        for &(point, seconds, boardings) in column {
            let slot = &mut next[point as usize];
            row_candidates[*slot] = candidate as u32;
            let money = mode.fare.map_or(0.0, |fare| fare.of(boardings)) as f32;
            time_s[*slot] = match mode.impedance {
                Impedance::Time | Impedance::Cost => seconds,
                Impedance::Money => money,
                Impedance::Generalized => seconds + money * seconds_per_money as f32,
            };
            *slot += 1;
        }
    }
    report.pairs = pairs;
    Ok(CostMatrix::Sparse {
        offsets,
        candidates: row_candidates,
        time_s,
        distance_m: None,
    })
}
