use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use netweevil_facility::{CostMatrix, SiteRole, SolveStatus};
use netweevil_h3::{CellLayer, PaintOp, cell_at, parse_resolution};
use netweevil_query::testing::{accelerated_engine, edge, metrics, topology};
use netweevil_query::{
    CostMatrixRequest, LabeledPoint, PreparedRoutingEngine, RouteRequest, SnapOptions,
};
use netweevil_transit::{
    PreparedTransitRouter, TransitFareOptions, TransitImportOptions, TransitModeOptions,
    TransitPoint, TransitQueryTime, TransitRouteRequest, import_gtfs,
};
use netweevil_transit_network::{FeedSelection, NetworkFeed, NetworkOptions, TransitNetworks};
use serde_json::json;

use crate::resolve::ResolvedPoint;
use crate::*;

const GRID: u32 = 7;
const STEP: f64 = 0.001;

/// A 7x7 street grid. The western column runs north only and the eastern
/// one south only, so direction matters. Every block takes `seconds`.
fn grid_engine(seconds: f64) -> PreparedRoutingEngine {
    let nodes = (0..GRID * GRID)
        .map(|id| {
            (
                6.0 + f64::from(id % GRID) * STEP,
                53.0 + f64::from(id / GRID) * STEP,
            )
        })
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    let mut costs = Vec::new();
    let mut way = 100;
    for id in 0..GRID * GRID {
        let column = id % GRID;
        if column + 1 < GRID {
            for (from, to) in [(id, id + 1), (id + 1, id)] {
                edges.push(edge(edges.len() as u32, from, to, way, 70));
                costs.push(seconds + f64::from(id % 3));
            }
            way += 1;
        }
        if id / GRID + 1 < GRID {
            let north = id + GRID;
            if column != GRID - 1 {
                edges.push(edge(edges.len() as u32, id, north, way, 110));
                costs.push(seconds * 1.5);
            }
            if column != 0 {
                edges.push(edge(edges.len() as u32, north, id, way, 110));
                costs.push(seconds * 1.5 + 1.0);
            }
            way += 1;
        }
    }
    accelerated_engine(topology(&nodes, &edges), &metrics(&costs))
}

fn at(id: &str, x: f64, y: f64) -> ResolvedPoint {
    ResolvedPoint {
        id: id.to_string(),
        lon: 6.0 + x * STEP,
        lat: 53.0 + y * STEP,
        cell: None,
    }
}

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn scattered(random: &mut Lcg, prefix: &str, count: usize) -> Vec<ResolvedPoint> {
    (0..count)
        .map(|index| {
            at(
                &format!("{prefix}{index}"),
                random.next() * 6.0,
                random.next() * 6.0,
            )
        })
        .collect()
}

#[derive(Default)]
struct Host {
    street: BTreeMap<String, Arc<PreparedRoutingEngine>>,
    transit: BTreeMap<String, Arc<PreparedTransitRouter>>,
    layers: BTreeMap<String, CellLayer>,
}

impl SitingHost for Host {
    fn street_engine(&self, profile_id: Option<&str>) -> anyhow::Result<StreetEngine> {
        let profile_id = profile_id.unwrap_or("car");
        Ok(StreetEngine {
            profile_id: profile_id.to_string(),
            engine: self
                .street
                .get(profile_id)
                .ok_or_else(|| anyhow::anyhow!("no profile '{profile_id}'"))?
                .clone(),
        })
    }

    fn stop_network(
        &self,
        feeds: &FeedSelection,
        _: &TransitModeOptions,
    ) -> anyhow::Result<Arc<dyn StopNetwork>> {
        let ids = feeds.names(|_| Ok(None))?;
        let routers = ids
            .iter()
            .map(|id| {
                self.transit
                    .get(id)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("no feed '{id}'"))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        if feeds.is_plain(&ids) {
            return Ok(routers[0].clone());
        }
        let feeds = routers.into_iter().map(NetworkFeed::scheduled).collect();
        let view = TransitNetworks::new().view(feeds, &NetworkOptions::new(0))?;
        Ok(Arc::new(view))
    }

    fn cell_layer(&self, layer_id: &str) -> anyhow::Result<CellLayer> {
        self.layers
            .get(layer_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no cell layer '{layer_id}'"))
    }
}

fn street_host() -> Host {
    let mut host = Host::default();
    host.street.insert("car".into(), Arc::new(grid_engine(8.0)));
    host.street
        .insert("walk".into(), Arc::new(grid_engine(55.0)));
    host
}

fn labeled(point: &ResolvedPoint) -> LabeledPoint {
    LabeledPoint {
        id: point.id.clone(),
        lon: point.lon,
        lat: point.lat,
        z: None,
    }
}

fn sparse_rows(costs: &CostMatrix) -> (&[usize], &[u32], &[f32], Option<&[f32]>) {
    match costs {
        CostMatrix::Sparse {
            offsets,
            candidates,
            time_s,
            distance_m,
        } => (offsets, candidates, time_s, distance_m.as_deref()),
        CostMatrix::Dense { .. } => panic!("layers are sparse"),
    }
}

fn street_mode(cutoff_s: f64) -> street::StreetMode<'static> {
    street::StreetMode {
        cost_model: None,
        cutoff_s,
        max_distance_m: None,
        impedance: Impedance::Time,
        value_of_time_per_hour: None,
        snap_max_distance_m: None,
    }
}

/// A street layer holds exactly the pairs whose independently routed
/// travel time is within the cutoff, with that route's time and distance,
/// in the direction asked for.
#[test]
fn street_layer_equals_pairwise_routes_within_the_cutoff() {
    let engine = grid_engine(8.0);
    let mut random = Lcg(7);
    let demand = scattered(&mut random, "d", 60);
    let candidates = scattered(&mut random, "c", 9);
    let cutoff = 70.0;
    let mut asymmetric = 0;
    for direction in [Direction::ToFacility, Direction::FromFacility] {
        let mut report = ModeReport::default();
        let layer = street::street_layer(
            &engine,
            &demand,
            &candidates,
            direction,
            &street_mode(cutoff),
            &mut report,
        )
        .unwrap();
        let (offsets, listed, time_s, distance_m) = sparse_rows(&layer);
        assert_eq!(offsets.len(), demand.len() + 1);
        assert!(report.search_bound.is_some());
        let mut pairs = 0;
        for (row, point) in demand.iter().enumerate() {
            let range = offsets[row]..offsets[row + 1];
            assert!(listed[range.clone()].is_sorted());
            for (column, site) in candidates.iter().enumerate() {
                let (origin, destination) = match direction {
                    Direction::ToFacility => (point, site),
                    Direction::FromFacility => (site, point),
                };
                let route = engine
                    .execute_route(&RouteRequest {
                        route_id: "check".into(),
                        origin: labeled(origin),
                        destination: labeled(destination),
                        snap: SnapOptions::default(),
                        connectivity: Default::default(),
                        fallback: Default::default(),
                        returns: Default::default(),
                        alternatives: Default::default(),
                        temporal: Default::default(),
                    })
                    .ok();
                let reverse = engine
                    .cost_matrix(&CostMatrixRequest {
                        origins: &[labeled(destination)],
                        destinations: &[labeled(origin)],
                        snap: SnapOptions::default(),
                        cost_model: None,
                    })
                    .unwrap()
                    .time_s[0];
                let found = listed[range.clone()]
                    .iter()
                    .position(|&listed| listed as usize == column)
                    .map(|found| range.start + found);
                let expected = route
                    .as_ref()
                    .map(|route| route.summary.total_travel_time_s)
                    .filter(|time| *time <= cutoff);
                assert_eq!(
                    found.is_some(),
                    expected.is_some(),
                    "pair ({row}, {column}) {direction:?}"
                );
                let (Some(found), Some(expected)) = (found, expected) else {
                    continue;
                };
                pairs += 1;
                assert!((f64::from(time_s[found]) - expected).abs() < 1e-3);
                let distance = route.unwrap().summary.total_distance_m as f64;
                assert!((f64::from(distance_m.unwrap()[found]) - distance).abs() < 1e-3);
                if (reverse - expected).abs() > 1.0 {
                    asymmetric += 1;
                }
            }
        }
        assert_eq!(pairs, report.pairs);
        assert!(pairs > 50 && pairs < demand.len() * candidates.len());
    }
    // The one-way columns make the two directions differ.
    assert!(asymmetric > 10);
}

/// Money and generalized impedances come from the cost model; the cutoff
/// stays a travel-time limit.
#[test]
fn street_layer_impedance_follows_the_cost_model() {
    let engine = grid_engine(8.0);
    let mut random = Lcg(3);
    let demand = scattered(&mut random, "d", 25);
    let candidates = scattered(&mut random, "c", 5);
    let model: netweevil_query::CostModel = serde_json::from_value(json!({
        "optimize": "fastest",
        "start_fee": 2.0,
        "per_km": 1.5,
        "zones": [{
            "id": "surge",
            "polygon": [[[6.002, 53.002], [6.005, 53.002], [6.005, 53.005], [6.002, 53.005]]],
            "fare_factor": 2.5
        }]
    }))
    .unwrap();
    let rows = demand.iter().map(labeled).collect::<Vec<_>>();
    let columns = candidates.iter().map(labeled).collect::<Vec<_>>();
    let dense = engine
        .cost_matrix(&CostMatrixRequest {
            origins: &rows,
            destinations: &columns,
            snap: SnapOptions::default(),
            cost_model: Some(&model),
        })
        .unwrap();
    let money = dense.money.as_ref().unwrap();
    for impedance in [Impedance::Money, Impedance::Generalized, Impedance::Time] {
        let mut mode = street_mode(60.0);
        mode.cost_model = Some(&model);
        mode.impedance = impedance;
        mode.value_of_time_per_hour = Some(12.0);
        let mut report = ModeReport::default();
        let layer = street::street_layer(
            &engine,
            &demand,
            &candidates,
            Direction::ToFacility,
            &mode,
            &mut report,
        )
        .unwrap();
        let (offsets, listed, values, _) = sparse_rows(&layer);
        let mut pairs = 0;
        for row in 0..demand.len() {
            for column in 0..candidates.len() {
                let index = dense.index(row, column);
                let found =
                    (offsets[row]..offsets[row + 1]).find(|&at| listed[at] as usize == column);
                assert_eq!(found.is_some(), dense.time_s[index] <= 60.0);
                let Some(found) = found else {
                    continue;
                };
                pairs += 1;
                let expected = match impedance {
                    Impedance::Money => money[index],
                    Impedance::Generalized => dense.time_s[index] + money[index] * 300.0,
                    _ => dense.time_s[index],
                };
                assert!(
                    (f64::from(values[found]) - expected).abs() < 1e-3 * expected.max(1.0),
                    "{impedance:?}: {} vs {expected}",
                    values[found]
                );
            }
        }
        assert!(pairs > 10);
    }
    // Without a cost model there is no money to use.
    let mut mode = street_mode(60.0);
    mode.impedance = Impedance::Money;
    assert!(
        street::street_layer(
            &engine,
            &demand,
            &candidates,
            Direction::ToFacility,
            &mode,
            &mut ModeReport::default()
        )
        .is_err()
    );
}

fn request(value: serde_json::Value) -> SitingRequest {
    serde_json::from_value(value).expect("request parses")
}

fn demand_json(points: &[ResolvedPoint]) -> serde_json::Value {
    json!(
        points
            .iter()
            .enumerate()
            .map(|(index, point)| json!({
                "id": point.id,
                "lon": point.lon,
                "lat": point.lat,
                "weight": 1 + index % 4,
                "segment": if index % 3 == 0 { "no_car" } else { "car" },
                "fields": {"elderly": (index % 5) as f64},
            }))
            .collect::<Vec<_>>()
    )
}

/// The planner's question on two street modes: sites chosen from a grid
/// of candidates, car unavailable to one segment, coverage stated per
/// mode, and a scenario on another weight field.
#[test]
fn run_solves_a_multimodal_problem_with_generated_candidates() {
    let host = street_host();
    let mut random = Lcg(19);
    let demand = scattered(&mut random, "d", 80);
    let request = request(json!({
        "analysis_id": "clinics",
        "demand": {"type": "points", "points": demand_json(&demand)},
        "candidates": {"type": "grid", "spacing_m": 100.0},
        "sites": [{"id": "existing", "lon": 6.003, "lat": 53.003, "role": "required"}],
        "modes": [
            {"type": "street", "name": "car", "cutoff_s": 120.0},
            {"type": "street", "name": "walk", "profile_id": "walk", "cutoff_s": 600.0}
        ],
        "combine": {
            "rule": {"type": "best"},
            "modes": [{"mode": "car", "penalty_s": 30.0, "excluded_segments": ["no_car"]}]
        },
        "problem": {
            "objective": {"type": "maximize_coverage", "coverage": {
                "type": "modes",
                "thresholds": [
                    {"mode": "car", "max_time_s": 40.0},
                    {"mode": "walk", "max_time_s": 240.0}
                ]
            }},
            "facilities": 3
        },
        "scenarios": [{
            "name": "elderly",
            "weight_field": "elderly",
            "problem": {
                "objective": {"type": "minimize_impedance"},
                "facilities": 2
            }
        }],
        "output": {"demand_points": true}
    }));
    let outcome = run(&host, &request).unwrap();
    let result = &outcome.result;
    assert_eq!(result.demand_count, 80);
    assert!(result.candidate_count > 20);
    assert_eq!(result.mode_names, ["car", "walk"]);
    assert_eq!(result.modes[0].profile_id.as_deref(), Some("car"));
    assert_eq!(result.modes[1].profile_id.as_deref(), Some("walk"));
    assert!(result.modes.iter().all(|mode| mode.pairs > 0));
    assert_eq!(result.solution.chosen.len(), 3);
    assert_eq!(result.sites.len(), 3);
    let required = (result.candidate_count - 1) as u32;
    assert!(result.solution.chosen.contains(&required));
    assert!(result.sites.iter().any(|site| site.id == "existing"));
    assert_ne!(result.solution.status, SolveStatus::Infeasible);
    let covered = result.solution.summary.covered_weight.unwrap();
    assert!(covered > 0.0 && covered <= result.solution.summary.total_weight);
    // Nobody of the segment without a car is allocated by car.
    assert_eq!(result.solution.allocation.len(), 80);
    for row in &result.solution.allocation {
        if row.demand % 3 == 0 {
            assert_ne!(row.mode, Some(0), "demand {} drives", row.demand);
        }
    }
    assert_eq!(result.demand.as_ref().unwrap().len(), 80);
    let scenario = &result.scenarios[0];
    assert_eq!(scenario.name, "elderly");
    assert_eq!(scenario.solution.chosen.len(), 2);
    let elderly: f64 = (0..80).map(|index| (index % 5) as f64).sum();
    assert!((scenario.solution.summary.total_weight - elderly).abs() < 1e-9);

    // Exports carry the geometry.
    let geojson = outcome.geojson(None, 1000).unwrap();
    let features = geojson["features"].as_array().unwrap();
    assert_eq!(
        features
            .iter()
            .filter(|feature| feature["properties"]["kind"] == "facility")
            .count(),
        3
    );
    let served = result
        .solution
        .allocation
        .iter()
        .filter(|row| row.facility.is_some())
        .count();
    assert_eq!(features.len(), 3 + served);
    assert_eq!(
        outcome.geojson(None, 5).unwrap()["features"]
            .as_array()
            .unwrap()
            .len(),
        8
    );
    let csv = outcome.allocation_csv(Some("elderly")).unwrap();
    assert_eq!(csv.lines().count(), 81);
    assert!(csv.starts_with("demand_id,demand_lon"));
    assert!(outcome.geojson(Some("missing"), 10).is_err());
    // Points did not come from cells.
    assert!(outcome.allocation_layer(None, "stored").is_err());
}

/// The same demand solved in both directions on one-way streets gives
/// different costs, and each matches its own layer.
#[test]
fn direction_changes_the_costs() {
    let host = street_host();
    let demand = vec![at("west", 0.0, 2.5), at("east", 6.0, 2.5)];
    let solve = |direction: &str| {
        run(
            &host,
            &request(json!({
                "demand": {"type": "points", "points": demand_json(&demand)},
                "candidates": {"type": "points", "points": [
                    {"id": "north-west", "lon": 6.0, "lat": 53.0055},
                    {"id": "north-east", "lon": 6.006, "lat": 53.0055}
                ]},
                "modes": [{"type": "street", "name": "car", "cutoff_s": 600.0}],
                "direction": direction,
                "problem": {"objective": {"type": "minimize_impedance"}, "facilities": 2}
            })),
        )
        .unwrap()
        .result
    };
    let to = solve("to_facility");
    let from = solve("from_facility");
    let time =
        |result: &SitingResult, demand: usize| result.solution.allocation[demand].time_s.unwrap();
    // The west column runs north only: straight up to the site, around
    // the block back. The east column is the mirror image.
    assert!(time(&to, 0) + 15.0 < time(&from, 0));
    assert!(time(&from, 1) + 15.0 < time(&to, 1));
}

fn population_layer() -> CellLayer {
    let resolution = parse_resolution(10).unwrap();
    let mut layer = CellLayer::new("population").unwrap();
    let mut random = Lcg(23);
    for index in 0..60 {
        let cell = cell_at(
            6.0 + random.next() * 6.0 * STEP,
            53.0 + random.next() * 6.0 * STEP,
            resolution,
        )
        .unwrap();
        layer
            .paint(
                [cell],
                "population",
                PaintOp::Add,
                10.0 + f64::from(index % 7),
            )
            .unwrap();
        layer
            .paint([cell], "no_car", PaintOp::Add, f64::from(index % 3))
            .unwrap();
        if index % 6 == 0 {
            layer.paint([cell], "site", PaintOp::Set, 1.0).unwrap();
            layer
                .paint([cell], "capacity", PaintOp::Set, 400.0)
                .unwrap();
        }
    }
    layer
}

/// Demand and candidates from a stored cell layer, segments from columns,
/// candidates from the demand itself or a cell cover, and the allocation
/// stored back as a layer.
#[test]
fn run_reads_cell_layers_and_stores_the_allocation() {
    let mut host = street_host();
    let layer = population_layer();
    let cells = layer.cells.len();
    host.layers.insert("population".into(), layer);
    let modes = json!([{"type": "street", "name": "car", "cutoff_s": 300.0}]);
    let problem = json!({"objective": {"type": "minimize_impedance"}, "facilities": 2});

    let outcome = run(
        &host,
        &request(json!({
            "demand": {"type": "layer", "layer_id": "population", "column": "population",
                       "fields": ["no_car"]},
            "candidates": {"type": "layer", "layer_id": "population", "column": "site",
                           "capacity_column": "capacity"},
            "modes": modes,
            "problem": {"objective": {"type": "minimize_impedance"}, "facilities": 2,
                        "capacitated": true},
            "scenarios": [{"name": "no_car", "weight_field": "no_car"}]
        })),
    )
    .unwrap();
    assert_eq!(outcome.result.demand_count, cells);
    assert!(outcome.result.candidate_count >= 5 && outcome.result.candidate_count <= 10);
    assert!(
        outcome
            .resolved
            .candidates
            .iter()
            .all(|site| site.capacity == Some(400.0))
    );
    assert!(
        outcome
            .result
            .solution
            .facilities
            .iter()
            .all(|site| site.weight <= 400.0 + 1e-6)
    );
    let stored = outcome.allocation_layer(None, "allocation").unwrap();
    assert_eq!(stored.cells.len(), cells);
    assert_eq!(
        stored.columns,
        ["weight", "served", "impedance", "time_s", "facility"]
    );
    let chosen = &outcome.result.solution.chosen;
    for values in stored.cells.values() {
        if let Some(facility) = values[4] {
            assert!(chosen.contains(&(facility as u32)));
        }
    }
    assert!(
        outcome
            .allocation_layer(Some("no_car"), "allocation")
            .is_ok()
    );

    // One demand point per cell and segment.
    let segmented = run(
        &host,
        &request(json!({
            "demand": {"type": "layer", "layer_id": "population", "segments": [
                {"segment": "all", "column": "population"},
                {"segment": "no_car", "column": "no_car"}
            ]},
            "candidates": {"type": "demand"},
            "modes": modes,
            "combine": {"modes": [{"mode": "car", "excluded_segments": ["no_car"]}]},
            "problem": problem
        })),
    )
    .unwrap();
    assert!(segmented.result.demand_count > cells);
    // Candidates are the distinct demand cells.
    assert_eq!(segmented.result.candidate_count, cells);
    let summary = &segmented.result.solution.summary;
    let no_car = summary
        .segments
        .iter()
        .find(|segment| segment.segment.as_deref() == Some("no_car"))
        .unwrap();
    assert_eq!(no_car.served_weight, 0.0);
    assert!(summary.served_weight > 0.0);

    let cover = run(
        &host,
        &request(json!({
            "demand": {"type": "layer", "layer_id": "population", "column": "population"},
            "candidates": {"type": "h3", "resolution": 9},
            "modes": modes,
            "problem": problem
        })),
    )
    .unwrap();
    assert!(cover.result.candidate_count >= 4);
    assert!(
        cover
            .resolved
            .candidate_points
            .iter()
            .all(|point| point.cell.is_some())
    );

    for (broken, message) in [
        (
            json!({"type": "layer", "layer_id": "missing", "column": "population"}),
            "missing",
        ),
        (
            json!({"type": "layer", "layer_id": "population", "column": "nope"}),
            "no column",
        ),
        (
            json!({"type": "layer", "layer_id": "population"}),
            "column or segments",
        ),
    ] {
        let error = run(
            &host,
            &request(json!({
                "demand": broken,
                "candidates": {"type": "demand"},
                "modes": modes,
                "problem": problem
            })),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains(message), "{error:#}");
    }
}

/// Requests that cannot work fail with a message naming the problem.
#[test]
fn run_rejects_inconsistent_requests() {
    let host = street_host();
    let demand = vec![at("a", 1.0, 1.0), at("b", 4.0, 4.0)];
    let base = json!({
        "demand": {"type": "points", "points": demand_json(&demand)},
        "candidates": {"type": "demand"},
        "modes": [{"type": "street", "name": "car"}],
        "problem": {"objective": {"type": "minimize_impedance"}, "facilities": 1}
    });
    let with = |key: &str, value: serde_json::Value| {
        let mut request = base.clone();
        request[key] = value;
        request
    };
    for (broken, message) in [
        (with("modes", json!([])), "at least one travel mode"),
        (
            with(
                "modes",
                json!([
                    {"type": "street", "name": "car"}, {"type": "street", "name": "car"}
                ]),
            ),
            "listed twice",
        ),
        (
            with(
                "modes",
                json!([{"type": "street", "name": "bike", "profile_id": "bike"}]),
            ),
            "no profile 'bike'",
        ),
        (
            with(
                "modes",
                json!([{"type": "transit", "name": "bus", "feed_id": "none",
                                  "datetime": "2026-05-11T09:00:00"}]),
            ),
            "no feed 'none'",
        ),
        (
            with("combine", json!({"modes": [{"mode": "tram"}]})),
            "not among the travel modes",
        ),
        (
            with(
                "scenarios",
                json!([{"name": "s", "weight_field": "children"}]),
            ),
            "no weight field 'children'",
        ),
        (
            with("candidates", json!({"type": "grid", "spacing_m": 0.0})),
            "spacing must be positive",
        ),
    ] {
        let error = run(&host, &request(broken)).unwrap_err();
        assert!(format!("{error:#}").contains(message), "{error:#}");
    }
    assert!(serde_json::from_value::<SitingRequest>(with("surprise", json!(1))).is_err());
    // An allocation beyond the row limit is left out with a warning.
    let outcome = run(
        &host,
        &request(with("output", json!({"max_allocation_rows": 1}))),
    )
    .unwrap();
    assert!(outcome.result.solution.allocation.is_empty());
    assert!(outcome.result.warnings[0].contains("max_allocation_rows"));
    assert_eq!(outcome.result.modes[0].cutoff_s, DEFAULT_CUTOFF_S);
}

/// The fixture feed; with `fares`, stops A and B are in zone `west`, C and
/// D in zone `east`, and GTFS Fares V1 prices rides by their zones.
fn gtfs_dir_with(fares: bool) -> PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("netweevil-siting-gtfs-{fares}-{unique}"));
    std::fs::create_dir_all(&dir).unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
    write(
        "agency.txt",
        "agency_id,agency_name,agency_url,agency_timezone\nA,Fixture,https://example.test,Europe/Amsterdam\n",
    );
    // Stops along latitude 53, 0.01 degrees (~670 m) apart.
    if fares {
        write(
            "stops.txt",
            "stop_id,stop_name,stop_lat,stop_lon,zone_id\nA,A,53.0,6.0,west\nB,B,53.0,6.01,west\nC,C,53.0,6.02,east\nD,D,53.0,6.03,east\n",
        );
        write(
            "fare_attributes.txt",
            "fare_id,price,currency_type,payment_method,transfers\nlocal,1.50,EUR,0,0\ncross,2.75,EUR,0,0\n",
        );
        write(
            "fare_rules.txt",
            "fare_id,route_id,origin_id,destination_id\nlocal,R,west,west\nlocal,R,east,east\ncross,R,west,east\ncross,R,east,west\n",
        );
    } else {
        write(
            "stops.txt",
            "stop_id,stop_name,stop_lat,stop_lon\nA,A,53.0,6.0\nB,B,53.0,6.01\nC,C,53.0,6.02\nD,D,53.0,6.03\n",
        );
    }
    write(
        "routes.txt",
        "route_id,route_short_name,route_long_name,route_type\nR,1,Line 1,3\n",
    );
    write(
        "calendar.txt",
        "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\nWEEK,1,1,1,1,1,1,1,20260501,20260531\n",
    );
    let mut trips = String::from("route_id,service_id,trip_id,trip_headsign,direction_id\n");
    let mut stop_times =
        String::from("trip_id,arrival_time,departure_time,stop_id,stop_sequence\n");
    // Eastbound every 20 minutes from 07:00, westbound every 30 from 07:05.
    for (trip, start) in (7 * 60..10 * 60).step_by(20).enumerate() {
        trips.push_str(&format!("R,WEEK,E{trip},D,0\n"));
        for (sequence, stop) in ["A", "B", "C", "D"].iter().enumerate() {
            let minute = start + sequence * 5;
            stop_times.push_str(&format!(
                "E{trip},{:02}:{:02}:00,{:02}:{:02}:00,{stop},{}\n",
                minute / 60,
                minute % 60,
                minute / 60,
                minute % 60,
                sequence + 1
            ));
        }
    }
    for (trip, start) in (7 * 60 + 5..10 * 60).step_by(30).enumerate() {
        trips.push_str(&format!("R,WEEK,W{trip},A,1\n"));
        for (sequence, stop) in ["D", "C", "B", "A"].iter().enumerate() {
            let minute = start + sequence * 6;
            stop_times.push_str(&format!(
                "W{trip},{:02}:{:02}:00,{:02}:{:02}:00,{stop},{}\n",
                minute / 60,
                minute % 60,
                minute / 60,
                minute % 60,
                sequence + 1
            ));
        }
    }
    write("trips.txt", &trips);
    write("stop_times.txt", &stop_times);
    dir
}

fn transit_router() -> PreparedTransitRouter {
    transit_router_with(false)
}

fn transit_router_with(fares: bool) -> PreparedTransitRouter {
    let dir = gtfs_dir_with(fares);
    let bundle = import_gtfs(
        &dir,
        TransitImportOptions {
            name: "line".into(),
            source_label: "fixture".into(),
            service_start_date: "2026-05-11".into(),
            service_days: 2,
            realtime_details: false,
        },
    )
    .unwrap();
    std::fs::remove_dir_all(dir).ok();
    PreparedTransitRouter::new(Arc::new(bundle))
}

fn transit_point(point: &ResolvedPoint) -> TransitPoint {
    TransitPoint {
        id: point.id.clone(),
        lon: point.lon,
        lat: point.lat,
        site_id: None,
        level: None,
        poi: None,
        space: None,
        z: None,
    }
}

fn along(id: &str, lon: f64) -> ResolvedPoint {
    ResolvedPoint {
        id: id.into(),
        lon,
        lat: 53.0,
        cell: None,
    }
}

/// A transit layer agrees with the transit router pair by pair: the same
/// pairs connect, and times equal the router's journeys, in both
/// directions.
#[test]
fn transit_layer_matches_transit_routes() {
    let router = transit_router();
    let modes = TransitModeOptions {
        max_access_distance_m: 400.0,
        max_egress_distance_m: 400.0,
        ..TransitModeOptions::default()
    };
    let demand = vec![
        along("at-a", 6.0),
        along("near-a", 6.002),
        along("near-b", 6.0085),
        along("between", 6.015),
        along("near-d", 6.031),
        along("nowhere", 6.2),
    ];
    let candidates = vec![
        along("site-c", 6.0205),
        along("site-d", 6.03),
        along("site-a", 5.999),
    ];
    let datetime = "2026-05-11T08:30:00";
    for direction in [Direction::ToFacility, Direction::FromFacility] {
        let mut report = ModeReport::default();
        let layer = transit::transit_layer(
            &router,
            &demand,
            &candidates,
            direction,
            &transit::TransitMode {
                datetime,
                search_window_s: None,
                window: None,
                modes: &modes,
                cutoff_s: 2400.0,
                impedance: Impedance::Time,
                fare: None,
                fares: None,
                value_of_time_per_hour: None,
            },
            &mut report,
        )
        .unwrap();
        let (offsets, listed, time_s, distance_m) = sparse_rows(&layer);
        assert!(distance_m.is_none());
        assert!(report.stop_rows.unwrap() > 0);
        let mut compared = 0;
        for (row, point) in demand.iter().enumerate() {
            let range = offsets[row]..offsets[row + 1];
            assert!(listed[range.clone()].is_sorted());
            for (column, site) in candidates.iter().enumerate() {
                let (origin, destination) = match direction {
                    Direction::ToFacility => (point, site),
                    Direction::FromFacility => (site, point),
                };
                let route = router
                    .execute_route(&TransitRouteRequest {
                        route_id: "check".into(),
                        origin: transit_point(origin),
                        destination: transit_point(destination),
                        time: TransitQueryTime {
                            datetime: datetime.into(),
                            arrive_by: direction == Direction::ToFacility,
                            search_window_s: 3600,
                        },
                        modes: modes.clone(),
                        returns: Default::default(),
                        alternatives: Default::default(),
                        fares: None,
                    })
                    .unwrap();
                let found = listed[range.clone()]
                    .iter()
                    .position(|&listed| listed as usize == column)
                    .map(|found| time_s[range.start + found]);
                let rides = route
                    .legs
                    .iter()
                    .any(|leg| leg.leg_type == netweevil_transit::TransitLegType::Transit);
                // A pair that shares a stop is a walk: the layer leaves it
                // to the street modes, the router walks or rides a loop.
                let shared = [6.0, 6.01, 6.02, 6.03].iter().any(|stop: &f64| {
                    (stop - point.lon).abs() < 0.0059 && (stop - site.lon).abs() < 0.0059
                });
                if shared {
                    // Only stop A is near both of these: no ride joins them.
                    if (row, column) == (0, 2) {
                        assert!(found.is_none());
                    }
                    continue;
                }
                if !rides {
                    assert!(found.is_none());
                    continue;
                }
                let summary = &route.summary;
                let anchor = 8 * 3600 + 30 * 60;
                let journey = match direction {
                    Direction::ToFacility => anchor - summary.departure_s,
                    Direction::FromFacility => summary.arrival_s.unwrap() - anchor,
                };
                if journey > 2400 {
                    assert!(found.is_none(), "pair ({row}, {column}) {direction:?}");
                    continue;
                }
                let found = found
                    .unwrap_or_else(|| panic!("pair ({row}, {column}) {direction:?} is missing"));
                assert!(
                    (found - journey as f32).abs() <= 2.0,
                    "pair ({row}, {column}) {direction:?}: layer {found}, route {journey}"
                );
                compared += 1;
            }
        }
        assert!(compared >= 4, "{direction:?} compared {compared}");
        // The far point has no stop within reach.
        assert_eq!(offsets[5], offsets[6]);
    }
}

/// With `fares`, the money of a pair is the fare the transit router
/// reports for the same journey: under the feed's GTFS fare rules and
/// under a fare model with a distance rate, in both directions.
#[test]
fn transit_layer_prices_journeys_with_fare_rules() {
    let router = transit_router_with(true);
    let modes = TransitModeOptions {
        max_access_distance_m: 400.0,
        max_egress_distance_m: 400.0,
        ..TransitModeOptions::default()
    };
    let demand = vec![
        along("near-a", 6.002),
        along("near-b", 6.0085),
        along("near-d", 6.031),
    ];
    let candidates = vec![along("site-c", 6.0205), along("site-a", 5.999)];
    let datetime = "2026-05-11T08:30:00";
    let feed_fares: TransitFareOptions =
        serde_json::from_value(json!({"source": "gtfs_v1"})).unwrap();
    let model_fares: TransitFareOptions = serde_json::from_value(json!({
        "model": {"currency": "EUR", "boarding_fare": 1.0, "per_km": 0.5}
    }))
    .unwrap();
    for fares in [&feed_fares, &model_fares] {
        for direction in [Direction::ToFacility, Direction::FromFacility] {
            let mut report = ModeReport::default();
            let layer = transit::transit_layer(
                &router,
                &demand,
                &candidates,
                direction,
                &transit::TransitMode {
                    datetime,
                    search_window_s: None,
                    window: None,
                    modes: &modes,
                    cutoff_s: 2400.0,
                    impedance: Impedance::Money,
                    fare: None,
                    fares: Some(fares),
                    value_of_time_per_hour: None,
                },
                &mut report,
            )
            .unwrap();
            assert_eq!(report.fare_currency.as_deref(), Some("EUR"));
            assert_eq!(report.unpriced_stop_rows, Some(0));
            let (offsets, listed, money, _) = sparse_rows(&layer);
            let mut compared = 0;
            let mut amounts = std::collections::BTreeSet::new();
            for (row, point) in demand.iter().enumerate() {
                for at in offsets[row]..offsets[row + 1] {
                    let site = &candidates[listed[at] as usize];
                    let (origin, destination) = match direction {
                        Direction::ToFacility => (point, site),
                        Direction::FromFacility => (site, point),
                    };
                    let route = router
                        .execute_route(&TransitRouteRequest {
                            route_id: "check".into(),
                            origin: transit_point(origin),
                            destination: transit_point(destination),
                            time: TransitQueryTime {
                                datetime: datetime.into(),
                                arrive_by: direction == Direction::ToFacility,
                                search_window_s: 3600,
                            },
                            modes: modes.clone(),
                            returns: Default::default(),
                            alternatives: Default::default(),
                            fares: Some(fares.clone()),
                        })
                        .unwrap();
                    let fare = route.summary.fare.as_ref().expect("the route is priced");
                    assert!(
                        (f64::from(money[at]) - fare.fare).abs() < 1e-3,
                        "{} to {} {direction:?}: layer {}, route {}",
                        origin.id,
                        destination.id,
                        money[at],
                        fare.fare
                    );
                    amounts.insert((money[at] * 1000.0).round() as i64);
                    compared += 1;
                }
            }
            assert!(compared >= 3, "{direction:?} compared {compared}");
            // Rides within a zone and across zones, or of different
            // lengths, cost different amounts.
            assert!(amounts.len() >= 2, "{amounts:?}");
        }
    }
    // The feed's rules price the zones as the fare table says.
    let layer = transit::transit_layer(
        &router,
        &demand[..1],
        &candidates[..1],
        Direction::ToFacility,
        &transit::TransitMode {
            datetime,
            search_window_s: None,
            window: None,
            modes: &modes,
            cutoff_s: 2400.0,
            impedance: Impedance::Money,
            fare: None,
            fares: Some(&feed_fares),
            value_of_time_per_hour: None,
        },
        &mut ModeReport::default(),
    )
    .unwrap();
    assert_eq!(sparse_rows(&layer).2, [2.75]);
    // Both fare forms at once, and searches by cost, are refused.
    let refused = |fare: Option<TransitFare>, fares: serde_json::Value| {
        let fares: TransitFareOptions = serde_json::from_value(fares).unwrap();
        let error = transit::transit_layer(
            &router,
            &demand,
            &candidates,
            Direction::ToFacility,
            &transit::TransitMode {
                datetime,
                search_window_s: None,
                window: None,
                modes: &modes,
                cutoff_s: 2400.0,
                impedance: Impedance::Money,
                fare,
                fares: Some(&fares),
                value_of_time_per_hour: None,
            },
            &mut ModeReport::default(),
        )
        .unwrap_err();
        format!("{error:#}")
    };
    assert!(refused(Some(TransitFare::default()), json!({})).contains("not both"));
    assert!(
        refused(None, json!({"optimize": {"objective": "cheapest"}})).contains("fares.optimize")
    );
}

/// Fares enter the impedance, a time window takes the best or the mean
/// over its samples, and transit combines with a street mode.
#[test]
fn transit_fares_windows_and_fusion() {
    let router = Arc::new(transit_router());
    let modes = TransitModeOptions {
        max_access_distance_m: 400.0,
        max_egress_distance_m: 400.0,
        ..TransitModeOptions::default()
    };
    let demand = vec![along("near-a", 6.002), along("near-b", 6.0085)];
    let candidates = vec![along("site-d", 6.03)];
    let layer = |window: Option<TimeWindow>, impedance: Impedance| {
        let layer = transit::transit_layer(
            &*router,
            &demand,
            &candidates,
            Direction::ToFacility,
            &transit::TransitMode {
                datetime: "2026-05-11T08:30:00",
                search_window_s: None,
                window,
                modes: &modes,
                cutoff_s: 3000.0,
                impedance,
                fare: Some(TransitFare {
                    flat: 1.0,
                    per_boarding: 2.0,
                }),
                fares: None,
                value_of_time_per_hour: Some(18.0),
            },
            &mut ModeReport::default(),
        )
        .unwrap();
        sparse_rows(&layer).2.to_vec()
    };
    let single = layer(None, Impedance::Time);
    assert_eq!(single.len(), 2);
    assert_eq!(layer(None, Impedance::Money), [3.0, 3.0]);
    let generalized = layer(None, Impedance::Generalized);
    for (generalized, time) in generalized.iter().zip(&single) {
        assert!((generalized - (time + 3.0 * 200.0)).abs() < 1e-3);
    }
    // Deadlines 08:30, 08:37, 08:44: the wait before the deadline varies
    // with the 20 minute headway.
    let window = |aggregate| TimeWindow {
        step_s: 420,
        count: 3,
        aggregate,
    };
    let best = layer(Some(window(WindowAggregate::Best)), Impedance::Time);
    let mean = layer(Some(window(WindowAggregate::Mean)), Impedance::Time);
    for index in 0..2 {
        assert!(best[index] <= single[index]);
        assert!(best[index] < mean[index]);
    }

    let mut host = street_host();
    let mut copy = router.bundle().clone();
    copy.feed_id = "copy".into();
    let copy = PreparedTransitRouter::new(Arc::new(copy));
    host.transit.insert("copy".into(), Arc::new(copy));
    host.transit.insert("line".into(), router);
    let mut document = json!({
            "demand": {"type": "points", "points": [
                {"id": "near-a", "lon": 6.002, "lat": 53.0, "weight": 5.0},
                {"id": "grid", "lon": 6.003, "lat": 53.003, "weight": 2.0}
            ]},
            "candidates": {"type": "points", "points": [
                {"id": "far", "lon": 6.03, "lat": 53.0},
                {"id": "near", "lon": 6.006, "lat": 53.006}
            ]},
            "modes": [
                {"type": "street", "name": "walk", "profile_id": "walk", "cutoff_s": 450.0},
                {"type": "transit", "name": "bus", "feed_id": "line",
                 "datetime": "2026-05-11T08:30:00", "cutoff_s": 3000.0,
                 "modes": {"max_access_distance_m": 400.0, "max_egress_distance_m": 400.0}}
            ],
            "problem": {"objective": {"type": "minimize_impedance"}, "facilities": 2}
    });
    let result = run(&host, &request(document.clone())).unwrap().result;
    // The feed with a copy of itself is the same network.
    let mode = document["modes"][1].as_object_mut().unwrap();
    mode.remove("feed_id");
    mode.insert("feed_ids".into(), json!(["line", "copy"]));
    let joined = run(&host, &request(document)).unwrap().result;
    assert_eq!(
        json!(joined.solution.allocation),
        json!(result.solution.allocation)
    );
    let merged = joined.modes[1]
        .feeds
        .iter()
        .map(|feed| feed.merged_run_count);
    assert_eq!(merged.collect::<Vec<_>>(), [0, 30]);

    assert_eq!(result.mode_names, ["walk", "bus"]);
    assert_eq!(result.modes[1].feed_id.as_deref(), Some("line"));
    assert_eq!(result.modes[1].network, "transit");
    let by_bus = result
        .solution
        .allocation
        .iter()
        .find(|row| row.mode == Some(1))
        .expect("someone rides");
    assert_eq!(by_bus.demand, 0);
    assert_eq!(by_bus.facility, Some(0));
}

#[test]
fn point_tables_read_csv_wkt_and_geojson() {
    let columns = PointColumns {
        weight: Some("people".into()),
        ..PointColumns::default()
    };
    let csv = "\u{feff}id,x,y,people,segment,elderly,note\r\n\
               a,6.5,53.2,4,\"car, mostly\",1,\"two\nlines\"\r\n\
               b,6.6,53.3,2.5,,0,\r\n";
    let demand = demand_from_rows(points_from_csv(csv, &columns).unwrap(), &columns).unwrap();
    assert_eq!(demand.len(), 2);
    assert_eq!(demand[0].id.as_deref(), Some("a"));
    assert_eq!((demand[0].lon, demand[0].lat), (6.5, 53.2));
    assert_eq!(demand[0].weight, 4.0);
    assert_eq!(demand[0].segment.as_deref(), Some("car, mostly"));
    assert_eq!(demand[0].fields.get("elderly"), Some(&1.0));
    assert!(!demand[0].fields.contains_key("note"));
    assert_eq!(demand[1].weight, 2.5);
    assert_eq!(demand[1].segment, None);

    // The layout QGIS writes: a WKT column and no coordinates.
    let wkt =
        "WKT,id,capacity,role\n\"POINT (6.5 53.2)\",w,10,required\n\"POINT Z (6.6 53.3 1)\",e,,\n";
    let sites = sites_from_rows(
        points_from_csv(wkt, &PointColumns::default()).unwrap(),
        &PointColumns::default(),
    )
    .unwrap();
    assert_eq!(sites[0].id.as_deref(), Some("w"));
    assert_eq!(sites[0].capacity, Some(10.0));
    assert_eq!(sites[0].role, SiteRole::Required);
    assert_eq!((sites[1].lon, sites[1].lat), (6.6, 53.3));
    assert_eq!(sites[1].capacity, None);
    assert_eq!(sites[1].role, SiteRole::Candidate);

    let geojson = serde_json::json!({"type": "FeatureCollection", "features": [
        {"type": "Feature", "properties": {"id": 7, "weight": 3},
         "geometry": {"type": "Point", "coordinates": [6.5, 53.2]}}
    ]});
    let demand = demand_from_rows(
        points_from_geojson(&geojson).unwrap(),
        &PointColumns::default(),
    )
    .unwrap();
    assert_eq!(demand[0].id.as_deref(), Some("7"));
    assert_eq!(demand[0].weight, 3.0);

    // A named weight column has to hold a value; a table needs positions.
    assert!(demand_from_rows(points_from_geojson(&geojson).unwrap(), &columns).is_err());
    assert!(points_from_csv("id,weight\na,1\n", &PointColumns::default()).is_err());
    assert!(points_from_csv("id,lon,lat\na,east,53\n", &PointColumns::default()).is_err());
}

#[test]
fn outcome_tables_round_trip_through_csv_geojson_and_geopackage() {
    let host = street_host();
    let demand = [
        at("d0", 0.0, 0.0),
        at("d1", 1.0, 0.0),
        at("d2", 5.0, 3.0),
        at("d3", 5.0, 4.0),
    ];
    let outcome = run(
        &host,
        &request(serde_json::json!({
            "demand": {"type": "points", "points": demand_json(&demand)},
            "candidates": {"type": "points", "points": [
                {"id": "west", "lon": at("w", 0.0, 0.0).lon, "lat": at("w", 0.0, 0.0).lat, "capacity": 9},
                {"id": "east", "lon": at("e", 5.0, 3.0).lon, "lat": at("e", 5.0, 3.0).lat},
                {"id": "far", "lon": at("f", 6.0, 6.0).lon, "lat": at("f", 6.0, 6.0).lat}
            ]},
            "modes": [{"type": "street", "name": "car", "cutoff_s": 3600}],
            "problem": {"objective": {"type": "minimize_impedance"}, "facilities": 2}
        })),
    )
    .unwrap();

    let sites = outcome.feature_table(Table::Sites, None).unwrap();
    let allocation = outcome.feature_table(Table::Allocation, None).unwrap();
    let candidates = outcome.feature_table(Table::Candidates, None).unwrap();
    let demand_table = outcome.feature_table(Table::Demand, None).unwrap();
    assert_eq!(sites.rows.len(), 2);
    assert_eq!(allocation.rows.len(), 4);
    assert_eq!(candidates.rows.len(), 3);
    assert_eq!(demand_table.rows.len(), 4);
    assert!(outcome.feature_table(Table::Sites, Some("nope")).is_err());

    let lines = allocation.to_geojson();
    assert_eq!(lines["features"][0]["geometry"]["type"], "LineString");
    assert_eq!(lines["features"][0]["properties"]["demand_id"], "d0");
    assert_eq!(lines["features"][0]["properties"]["facility_id"], "west");
    let csv = candidates.to_csv();
    assert!(csv.starts_with("id,lon,lat,candidate,role,"), "{csv}");
    assert_eq!(csv.lines().count(), 4);

    // The candidates table is a candidate source again, from each format.
    let columns = PointColumns::default();
    let from_csv = sites_from_rows(points_from_csv(&csv, &columns).unwrap(), &columns).unwrap();
    let from_geojson = sites_from_rows(
        points_from_geojson(&candidates.to_geojson()).unwrap(),
        &columns,
    )
    .unwrap();
    let path = std::env::temp_dir().join(format!(
        "netweevil-siting-{}-{}.gpkg",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let written = outcome.write_geopackage(&path, None);
    let from_package = points_from_geopackage(&path, Some("candidates"));
    let demand_back = points_from_geopackage(&path, Some("demand"));
    // Four feature tables, so a layer has to be named.
    let unnamed = points_from_geopackage(&path, None);
    let lines_as_points = points_from_geopackage(&path, Some("allocation"));
    let _ = std::fs::remove_file(&path);
    written.unwrap();
    let from_package = sites_from_rows(from_package.unwrap(), &columns).unwrap();
    for sites in [&from_csv, &from_geojson, &from_package] {
        assert_eq!(sites.len(), 3);
        assert_eq!(sites[0].id.as_deref(), Some("west"));
        assert_eq!(sites[0].capacity, Some(9.0));
        assert_eq!(sites[1].capacity, None);
        assert!((sites[2].lon - at("f", 6.0, 6.0).lon).abs() < 1e-9);
        assert!((sites[2].lat - at("f", 6.0, 6.0).lat).abs() < 1e-9);
    }
    let demand_back = demand_from_rows(demand_back.unwrap(), &columns).unwrap();
    assert_eq!(demand_back.len(), 4);
    assert_eq!(demand_back[2].id.as_deref(), Some("d2"));
    assert!(unnamed.is_err());
    assert!(lines_as_points.is_err());
}
