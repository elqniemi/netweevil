use std::collections::BTreeMap;
use std::sync::Arc;

use netweevil_h3::{CellLayer, cell_at, cell_center, parse_resolution};
use netweevil_query::testing::{accelerated_engine, edge, metrics, topology};
use netweevil_query::{DispatchVehicle, PreparedRoutingEngine};
use netweevil_vrp::io::vroom::parse_vroom;
use netweevil_vrp::io::{StopType, read_stops_csv, read_vrplib_solution};
use netweevil_vrp::{SolveOptions, UnassignedReason, validate};
use serde_json::json;
use time::OffsetDateTime;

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

fn lon(x: f64) -> f64 {
    6.0 + x * STEP
}

fn lat(y: f64) -> f64 {
    53.0 + y * STEP
}

struct Host {
    street: BTreeMap<String, Arc<PreparedRoutingEngine>>,
    /// Engines that replace the profile's from an instant on.
    later: Vec<(OffsetDateTime, Arc<PreparedRoutingEngine>)>,
    layers: BTreeMap<String, CellLayer>,
}

impl Host {
    fn new() -> Self {
        let mut street = BTreeMap::new();
        street.insert("car".to_owned(), Arc::new(grid_engine(10.0)));
        Self {
            street,
            later: Vec::new(),
            layers: BTreeMap::new(),
        }
    }
}

impl PlanHost for Host {
    fn street_engine(
        &self,
        profile_id: Option<&str>,
        at: Option<OffsetDateTime>,
    ) -> anyhow::Result<StreetEngine> {
        let profile_id = profile_id.unwrap_or("car");
        let mut engine = self
            .street
            .get(profile_id)
            .ok_or_else(|| anyhow::anyhow!("no profile '{profile_id}'"))?
            .clone();
        let mut traffic = None;
        if let Some(at) = at {
            for (from, later) in &self.later {
                if at >= *from {
                    engine = later.clone();
                    traffic = Some("test".to_owned());
                }
            }
        }
        Ok(StreetEngine {
            profile_id: profile_id.to_owned(),
            engine,
            traffic,
        })
    }

    fn cell_layer(&self, layer_id: &str) -> anyhow::Result<CellLayer> {
        self.layers
            .get(layer_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no cell layer '{layer_id}'"))
    }
}

fn request(value: serde_json::Value) -> VrpRequest {
    serde_json::from_value(value).expect("request")
}

fn solve(host: &Host, request: &VrpRequest) -> VrpOutcome {
    let outcome = run(host, request, &mut |_| true).expect("run");
    let violations = validate(&outcome.problem, &outcome.solution);
    assert!(violations.is_empty(), "{violations:#?}");
    outcome
}

fn jobs(points: &[(f64, f64)]) -> Vec<serde_json::Value> {
    points
        .iter()
        .enumerate()
        .map(|(index, (x, y))| {
            json!({"id": format!("j{index}"), "lon": lon(*x), "lat": lat(*y), "delivery": [1], "service_s": 60})
        })
        .collect()
}

const SPREAD: [(f64, f64); 8] = [
    (1.0, 1.0),
    (5.0, 1.0),
    (1.0, 5.0),
    (5.0, 5.0),
    (2.0, 3.0),
    (4.0, 3.0),
    (3.0, 0.0),
    (3.0, 6.0),
];

fn base(extra: serde_json::Value) -> VrpRequest {
    let mut value = json!({
        "analysis_id": "test",
        "fleet": {
            "depots": [{"id": "hub", "lon": lon(3.0), "lat": lat(3.0)}],
            "vehicle_types": [{"type_id": "van", "depot": "hub", "count": 3, "capacity": [3]}]
        },
        "jobs": jobs(&SPREAD),
        "options": {"seed": 1, "threads": 1, "max_iterations": 300}
    });
    for (key, entry) in extra.as_object().cloned().unwrap_or_default() {
        value[key] = entry;
    }
    request(value)
}

#[test]
fn a_plan_follows_the_network() {
    let host = Host::new();
    let outcome = solve(&host, &base(json!({})));
    let result = &outcome.result;
    assert!(result.plan.feasible, "{result:#?}");
    assert_eq!(result.jobs, 8);
    assert_eq!(result.vehicles, 3);
    assert_eq!(result.locations, 9);
    assert_eq!(result.matrices.len(), 1);
    assert_eq!(result.matrices[0].profile_id, "car");
    assert_eq!(result.matrices[0].unreachable_locations, 0);
    assert_eq!(result.objective.minimize, "time");
    assert_eq!(result.plan.routes.len(), 3);
    // Leg values are those of the engine's own matrix.
    let points: Vec<(f64, f64)> = std::iter::once((lon(3.0), lat(3.0)))
        .chain(SPREAD.iter().map(|(x, y)| (lon(*x), lat(*y))))
        .collect();
    let matrix =
        matrices::cost_matrix(&host.street["car"], &points, &Default::default(), None).unwrap();
    let mut served = Vec::new();
    for route in &result.plan.routes {
        assert!(route.vehicle.starts_with("van-"), "{}", route.vehicle);
        assert_eq!(route.vehicle_type, "van");
        assert_eq!(route.profile, "car");
        assert!(route.delivery[0] <= 3.0);
        let (mut distance, mut time) = (0.0, 0.0);
        for pair in route.stops.windows(2) {
            let (from, to) = (
                pair[0].location_index.unwrap(),
                pair[1].location_index.unwrap(),
            );
            distance += matrix.distance_m[matrix.index(from, to)];
            time += matrix.time_s[matrix.index(from, to)];
            assert!(pair[1].arrival_s >= pair[0].departure_s);
        }
        assert!((route.distance_m - distance).abs() < 1e-6, "{route:#?}");
        assert!((route.travel_time_s - time).abs() < 1e-6);
        // Time is the objective: the cost is the travel time.
        assert!((route.cost - time).abs() < 1e-6);
        assert!((route.duration_s - time - route.service_s).abs() < 1e-6);
        assert_eq!(route.stops.first().unwrap().kind, StopType::Start);
        assert_eq!(route.stops.first().unwrap().id, "hub");
        assert_eq!(route.stops.last().unwrap().kind, StopType::End);
        assert!(route.money.is_none());
        served.extend(
            route
                .stops
                .iter()
                .filter(|stop| stop.kind == StopType::Job)
                .map(|stop| stop.id.clone()),
        );
    }
    served.sort();
    assert_eq!(served.len(), 8);
    served.dedup();
    assert_eq!(served.len(), 8);
    assert!(
        (result.plan.summary.distance_m
            - result
                .plan
                .routes
                .iter()
                .map(|route| route.distance_m)
                .sum::<f64>())
        .abs()
            < 1e-6
    );

    // The same request gives the same plan.
    let again = solve(&host, &base(json!({})));
    assert_eq!(again.result.plan.routes, result.plan.routes);
}

#[test]
fn the_objective_chooses_what_a_leg_costs() {
    let host = Host::new();
    let model = json!({"per_km": 2.0, "start_fee": 5.0, "value_of_time_per_hour": 36.0});
    let fleet = |extra: serde_json::Value| {
        let mut vehicle = json!({"type_id": "van", "depot": "hub", "count": 3, "capacity": [3],
            "cost_model": model});
        for (key, entry) in extra.as_object().cloned().unwrap_or_default() {
            vehicle[key] = entry;
        }
        json!({"depots": [{"id": "hub", "lon": lon(3.0), "lat": lat(3.0)}], "vehicle_types": [vehicle]})
    };
    let money = solve(
        &host,
        &base(json!({"fleet": fleet(json!({})), "objective": {"minimize": "money"}})),
    );
    let plan = &money.result.plan;
    assert_eq!(money.result.objective.minimize, "money");
    assert!(money.result.matrices[0].cost_model);
    for route in &plan.routes {
        // 2 per km and the start fee once.
        let expected = 5.0 + route.distance_m / 1000.0 * 2.0;
        assert!((route.money.unwrap() - expected).abs() < 1e-6, "{route:#?}");
        assert!((route.cost - expected).abs() < 1e-6);
        assert_eq!(route.stops[0].money, Some(5.0));
    }
    assert!(
        (plan.summary.money.unwrap() - plan.routes.iter().map(|r| r.money.unwrap()).sum::<f64>())
            .abs()
            < 1e-9
    );
    assert!((plan.summary.cost - plan.summary.money.unwrap()).abs() < 1e-6);

    // Generalized: seconds plus money at 36 per hour, 100 s per unit.
    let generalized = solve(
        &host,
        &base(json!({"fleet": fleet(json!({})), "objective": {"minimize": "generalized"}})),
    );
    for route in &generalized.result.plan.routes {
        let expected = route.travel_time_s + route.money.unwrap() * 100.0;
        assert!((route.cost - expected).abs() < 1e-6, "{route:#?}");
    }
    // Distance: the limit on distance applies.
    let distance = solve(
        &host,
        &base(json!({"fleet": fleet(json!({"max_distance_m": 900.0})),
            "objective": {"minimize": "distance"}})),
    );
    for route in &distance.result.plan.routes {
        assert!(route.distance_m <= 900.0 + 1e-6);
        assert!((route.cost - route.distance_m).abs() < 1e-6);
        // Money is reported under any objective.
        assert!(route.money.is_some());
    }
    assert!(!distance.result.plan.unassigned.is_empty());

    // What cannot be meant is an error.
    let error = run(
        &host,
        &base(json!({"objective": {"minimize": "money"}})),
        &mut |_| true,
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("needs a cost_model"),
        "{error:#}"
    );
    let mut limited = base(json!({}));
    limited.fleet.vehicle_types[0].max_distance_m = Some(500.0);
    let error = run(&host, &limited, &mut |_| true).unwrap_err();
    assert!(
        format!("{error:#}").contains("minimize = distance"),
        "{error:#}"
    );
}

#[test]
fn vehicle_types_with_other_profiles_get_their_own_matrices() {
    let mut host = Host::new();
    host.street
        .insert("bike".to_owned(), Arc::new(grid_engine(40.0)));
    let request = base(json!({"fleet": {
    "depots": [{"id": "hub", "lon": lon(3.0), "lat": lat(3.0)}],
    "vehicle_types": [
        {"type_id": "van", "depot": "hub", "count": 1, "capacity": [4]},
        {"type_id": "bike", "depot": "hub", "count": 2, "capacity": [2], "profile_id": "bike"},
        {"type_id": "tolled", "depot": "hub", "count": 1, "capacity": [4],
         "cost_model": {"per_km": 1.0}}
    ]}}));
    let outcome = solve(&host, &request);
    let result = &outcome.result;
    assert!(result.plan.feasible);
    // The van and the tolled type share a street profile but not a
    // cost model, so there are three sets of matrices.
    assert_eq!(result.matrices.len(), 3);
    assert_eq!(outcome.problem.profiles.len(), 3);
    let (car, bike) = (&outcome.problem.profiles[0], &outcome.problem.profiles[1]);
    assert!(bike.durations.get(0, 1) > 3.0 * car.durations.get(0, 1));
    for route in &result.plan.routes {
        let expected = if route.vehicle_type == "bike" {
            "bike"
        } else {
            "car"
        };
        assert_eq!(route.profile, expected);
        assert_eq!(route.money.is_some(), route.vehicle_type == "tolled");
    }
}

#[test]
fn listed_vehicles_start_where_they_stand() {
    let host = Host::new();
    let mut plan = base(json!({}));
    plan.fleet.vehicle_types[0].count = Some(0);
    plan.fleet.vehicle_types[0].capacity = vec![5.0];
    plan.fleet.vehicle_types[0].open_end = true;
    plan.fleet.vehicles = vec![
        DispatchVehicle {
            id: "west".to_owned(),
            lon: lon(0.0),
            lat: lat(3.0),
            vehicle_type: Some("van".to_owned()),
        },
        DispatchVehicle {
            id: "east".to_owned(),
            lon: lon(6.0),
            lat: lat(3.0),
            vehicle_type: None,
        },
    ];
    let outcome = solve(&host, &plan);
    let routes = &outcome.result.plan.routes;
    assert!(outcome.result.plan.feasible);
    assert_eq!(routes.len(), 2);
    for route in routes {
        let start = &route.stops[0];
        let expected = if route.vehicle == "west" {
            lon(0.0)
        } else {
            lon(6.0)
        };
        assert!(["west", "east"].contains(&route.vehicle.as_str()));
        assert_eq!(start.location.unwrap()[0], expected);
        // An open route ends at its last job.
        let end = route.stops.last().unwrap();
        assert_eq!(end.kind, StopType::End);
        assert!(end.location.is_none());
    }
    // A vehicle of an unknown type is an error.
    plan.fleet.vehicles[0].vehicle_type = Some("truck".to_owned());
    assert!(run(&host, &plan, &mut |_| true).is_err());
}

#[test]
fn jobs_come_from_a_cell_layer_and_the_plan_goes_back() {
    let mut host = Host::new();
    let resolution = parse_resolution(10).unwrap();
    let mut layer = CellLayer::new("orders").unwrap();
    layer.columns = vec!["parcels".to_owned(), "returns".to_owned()];
    let mut cells = Vec::new();
    for (x, y, parcels) in [
        (1.0, 1.0, 2.0),
        (5.0, 2.0, 7.0),
        (2.0, 5.0, 0.0),
        (4.0, 5.0, 1.0),
    ] {
        let cell = cell_at(lon(x), lat(y), resolution).unwrap();
        layer.cells.insert(cell, vec![Some(parcels), Some(1.0)]);
        cells.push(cell);
    }
    host.layers.insert("orders".to_owned(), layer);
    let mut plan = base(json!({"job_layers": [
        {"layer_id": "orders", "column": "parcels", "max_amount": 3, "service_s": 30,
         "service_s_per_unit": 10, "id_prefix": "cell-"}]}));
    plan.jobs.clear();
    plan.fleet.vehicle_types[0].capacity = vec![3.0];
    plan.fleet.vehicle_types[0].count = Some(4);
    let outcome = solve(&host, &plan);
    let result = &outcome.result;
    assert!(result.plan.feasible, "{result:#?}");
    // 2 -> one job, 7 -> three jobs, 0 -> none, 1 -> one job.
    assert_eq!(result.jobs, 5);
    let split: Vec<&str> = result
        .plan
        .routes
        .iter()
        .flat_map(|route| &route.stops)
        .filter(|stop| stop.id.contains('#'))
        .map(|stop| stop.id.as_str())
        .collect();
    assert_eq!(split.len(), 3);
    assert!(
        split
            .iter()
            .all(|id| id.starts_with(&format!("cell-{}", cells[1])))
    );
    let stop = result
        .plan
        .routes
        .iter()
        .flat_map(|route| &route.stops)
        .find(|stop| stop.id == format!("cell-{}", cells[0]))
        .unwrap();
    let [x, y] = cell_center(cells[0]);
    assert_eq!(stop.location, Some([x, y]));
    assert_eq!(stop.service_s, 30.0 + 2.0 * 10.0);

    let stored = outcome.cell_layer("plan").unwrap();
    assert_eq!(stored.cells.len(), 3);
    assert!((stored.value(cells[1], "amount").unwrap() - 7.0).abs() < 1e-9);
    assert!((stored.value(cells[1], "served").unwrap() - 7.0).abs() < 1e-9);
    assert_eq!(stored.value(cells[1], "unserved"), Some(0.0));
    assert!(stored.value(cells[0], "route").unwrap() >= 1.0);
    assert!(stored.value(cells[0], "arrival_s").is_some());

    // A cell too large for any vehicle stays out and shows as unserved.
    plan.job_layers[0].max_amount = None;
    let outcome = solve(&host, &plan);
    assert!(!outcome.result.plan.feasible);
    let stored = outcome.cell_layer("plan").unwrap();
    assert_eq!(stored.value(cells[1], "unserved"), Some(7.0));
    assert_eq!(stored.value(cells[1], "route"), None);
    // A plan without layer jobs has no layer to store.
    assert!(solve(&host, &base(json!({}))).cell_layer("plan").is_err());
    // An unknown column names the ones there are.
    plan.job_layers[0].column = Some("boxes".to_owned());
    let error = run(&host, &plan, &mut |_| true).unwrap_err();
    assert!(
        format!("{error:#}").contains("parcels, returns"),
        "{error:#}"
    );
}

#[test]
fn jobs_off_the_network_are_unreachable() {
    let host = Host::new();
    let mut plan = base(json!({"snap_max_distance_m": 100.0}));
    plan.jobs.push(Job::at("far", 6.5, 53.5));
    let outcome = solve(&host, &plan);
    let result = &outcome.result;
    assert!(!result.plan.feasible);
    assert_eq!(result.plan.unassigned.len(), 1);
    assert_eq!(result.plan.unassigned[0].id, "far");
    assert_eq!(
        result.plan.unassigned[0].reason,
        UnassignedReason::Unreachable
    );
    assert_eq!(result.matrices[0].unreachable_locations, 1);
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.contains("no way to or from"))
    );
    // Everything else is served as before.
    assert_eq!(
        result
            .plan
            .routes
            .iter()
            .map(|route| route.stop_count)
            .sum::<usize>(),
        8
    );
}

#[test]
fn geometry_follows_the_streets() {
    let host = Host::new();
    let outcome = solve(&host, &base(json!({"output": {"geometry": true}})));
    let result = &outcome.result;
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    for route in &result.plan.routes {
        let line = route.geometry.as_ref().expect("geometry");
        assert!(line.len() > route.stops.len());
        assert_eq!(line[0], [lon(3.0), lat(3.0)]);
        assert_eq!(*line.last().unwrap(), [lon(3.0), lat(3.0)]);
        // Consecutive points are one block apart at most.
        for pair in line.windows(2) {
            let step = (pair[0][0] - pair[1][0]).abs() + (pair[0][1] - pair[1][1]).abs();
            assert!(step <= STEP * 1.0001, "{pair:?}");
        }
    }
    let collection = outcome.geojson();
    let line = collection["features"]
        .as_array()
        .unwrap()
        .iter()
        .find(|feature| feature["properties"]["feature_type"] == "route")
        .unwrap();
    assert_eq!(line["properties"]["routed_geometry"], true);
    // Beyond the leg limit the geometry is left out and said so.
    let outcome = solve(
        &host,
        &base(json!({"output": {"geometry": true, "max_geometry_legs": 3}})),
    );
    assert!(
        outcome
            .result
            .plan
            .routes
            .iter()
            .all(|route| route.geometry.is_none())
    );
    assert!(
        outcome
            .result
            .warnings
            .iter()
            .any(|warning| warning.contains("max_geometry_legs"))
    );
}

#[test]
fn traffic_at_the_departure_time_and_later_slices() {
    let mut host = Host::new();
    let noon = netweevil_query::parse_datetime("2026-03-02T12:00:00+01:00").unwrap();
    host.later = vec![(noon, Arc::new(grid_engine(30.0)))];
    let free = solve(&host, &base(json!({})));
    // Departure in the slow period: every travel time is the slow one.
    let slow = solve(
        &host,
        &base(json!({"departure_time": "2026-03-02T12:00:00+01:00"})),
    );
    assert_eq!(slow.result.matrices[0].traffic.as_deref(), Some("test"));
    assert!(slow.result.plan.summary.travel_time_s > 2.0 * free.result.plan.summary.travel_time_s);
    // Departure before it with a slice at noon: legs from then on slow.
    let sliced = base(json!({
        "departure_time": "2026-03-02T11:58:00+01:00",
        "traffic_slices_s": [60, 120, 600]
    }));
    let outcome = solve(&host, &sliced);
    // 60 s is still the free period: only the two later slices differ.
    assert_eq!(outcome.result.matrices[0].time_slices, 2);
    assert_eq!(outcome.problem.profiles[0].time_slices[0].start, 120.0);
    let travel = outcome.result.plan.summary.travel_time_s;
    assert!(travel > free.result.plan.summary.travel_time_s);
    assert!(travel < slow.result.plan.summary.travel_time_s);
    // Without traffic the request says so.
    let mut plain = Host::new();
    plain.later.clear();
    let outcome = solve(
        &plain,
        &base(json!({"departure_time": "2026-03-02T12:00:00+01:00"})),
    );
    assert!(
        outcome
            .result
            .warnings
            .iter()
            .any(|warning| warning.contains("no traffic"))
    );
    assert!(
        run(
            &plain,
            &base(json!({"traffic_slices_s": [600]})),
            &mut |_| true
        )
        .is_err()
    );
}

#[test]
fn time_windows_shipments_skills_and_groups() {
    let host = Host::new();
    let plan = request(json!({
        "fleet": {
            "depots": [
                {"id": "hub", "lon": lon(3.0), "lat": lat(3.0),
                 "time_window": {"earliest_s": 28800, "latest_s": 64800}},
                {"id": "yard", "lon": lon(0.0), "lat": lat(0.0)}
            ],
            "vehicle_types": [
                {"type_id": "van", "depot": "hub", "count": 1, "capacity": [4],
                 "skills": ["cold"], "max_duration_s": 7200, "latest_start_s": 29000,
                 "breaks": [{"earliest_s": 29500, "latest_s": 30000, "duration_s": 600}]},
                {"type_id": "truck", "depot": "yard", "end_depot": "hub", "count": 1,
                 "capacity": [10], "reload_depots": ["hub"]}
            ]
        },
        "jobs": [
            {"id": "frozen", "lon": lon(5.0), "lat": lat(5.0), "delivery": [1], "skills": ["cold"],
             "time_windows": [{"earliest_s": 30600, "latest_s": 31200}]},
            {"id": "a", "lon": lon(1.0), "lat": lat(4.0), "delivery": [2], "group": "either"},
            {"id": "b", "lon": lon(6.0), "lat": lat(0.0), "delivery": [2], "group": "either"},
            {"id": "bonus", "lon": lon(6.0), "lat": lat(6.0), "delivery": [1], "required": false,
             "prize": 1.0},
            {"id": "truck-only", "lon": lon(2.0), "lat": lat(1.0), "delivery": [1],
             "vehicle_types": ["truck"]}
        ],
        "shipments": [
            {"id": "crate", "amount": [3],
             "pickup": {"lon": lon(1.0), "lat": lat(1.0), "service_s": 120},
             "delivery": {"lon": lon(4.0), "lat": lat(2.0), "service_s": 120}}
        ],
        "options": {"seed": 3, "threads": 1, "max_iterations": 400},
        "initial_solution": [{"vehicle": "truck", "stops": ["crate", "truck-only", "crate"]}]
    }));
    let outcome = solve(&host, &plan);
    let result = &outcome.result;
    assert!(result.plan.feasible, "{result:#?}");
    let stop = |id: &str, kind: StopType| {
        result.plan.routes.iter().find_map(|route| {
            route
                .stops
                .iter()
                .find(|stop| stop.id == id && stop.kind == kind)
                .map(|stop| (route, stop))
        })
    };
    let (route, frozen) = stop("frozen", StopType::Job).unwrap();
    assert_eq!(route.vehicle, "van");
    assert!((30600.0..=31200.0).contains(&frozen.start_s));
    assert!(route.start_s >= 28800.0);
    assert!(route.stops.iter().any(|stop| stop.kind == StopType::Break));
    let (pickup_route, pickup) = stop("crate", StopType::Pickup).unwrap();
    let (delivery_route, delivery) = stop("crate", StopType::Delivery).unwrap();
    assert_eq!(pickup_route.vehicle, delivery_route.vehicle);
    assert!(pickup.departure_s <= delivery.arrival_s);
    assert_eq!(
        stop("truck-only", StopType::Job).unwrap().0.vehicle,
        "truck"
    );
    // One of the group, and the bonus job does not pay.
    assert_eq!(
        usize::from(stop("a", StopType::Job).is_some())
            + usize::from(stop("b", StopType::Job).is_some()),
        1
    );
    let reasons: BTreeMap<&str, UnassignedReason> = result
        .plan
        .unassigned
        .iter()
        .map(|entry| (entry.id.as_str(), entry.reason))
        .collect();
    assert_eq!(reasons["bonus"], UnassignedReason::NotProfitable);
    assert!(
        reasons
            .values()
            .any(|reason| *reason == UnassignedReason::GroupAlternative)
    );
    // The truck starts at the yard and ends at the hub.
    let truck = result
        .plan
        .routes
        .iter()
        .find(|route| route.vehicle == "truck")
        .unwrap();
    assert_eq!(truck.stops[0].id, "yard");
    assert_eq!(truck.stops.last().unwrap().id, "hub");
}

#[test]
fn every_format_is_written_and_reads_back() {
    let host = Host::new();
    let outcome = solve(&host, &base(json!({"output": {"geometry": true}})));
    let plan = &outcome.result.plan;
    let order = |route: &netweevil_vrp::io::PlanRoute| -> Vec<String> {
        route
            .stops
            .iter()
            .filter(|stop| stop.kind == StopType::Job)
            .map(|stop| stop.id.clone())
            .collect()
    };
    let expected: Vec<Vec<String>> = plan.routes.iter().map(order).collect();
    let ids = |routes: &[netweevil_vrp::InitialRoute]| -> Vec<Vec<String>> {
        routes
            .iter()
            .map(|route| {
                route
                    .stops
                    .iter()
                    .map(|stop| match stop {
                        netweevil_vrp::Stop::Client(index) => {
                            outcome.problem.clients[*index].name.clone()
                        }
                        _ => unreachable!(),
                    })
                    .collect()
            })
            .collect()
    };
    let Rendered::Text(csv) = outcome.render(OutputFormat::Csv).unwrap() else {
        panic!("csv is text");
    };
    assert_eq!(
        ids(&read_stops_csv(&csv, &outcome.problem).unwrap()),
        expected
    );
    let Rendered::Text(sol) = outcome.render(OutputFormat::Sol).unwrap() else {
        panic!("sol is text");
    };
    let file = read_vrplib_solution(&sol, &outcome.problem).unwrap();
    assert_eq!(ids(&file.routes), expected);
    assert!((file.cost.unwrap() - plan.summary.cost).abs() < 1e-6);
    let Rendered::Json(vroom) = outcome.render(OutputFormat::Vroom).unwrap() else {
        panic!("vroom is json");
    };
    assert_eq!(vroom["code"], 0);
    assert_eq!(vroom["routes"].as_array().unwrap().len(), plan.routes.len());
    assert!(vroom["routes"][0]["geometry"].is_string());
    assert_eq!(vroom["routes"][0]["vehicle"], "van-1");
    assert!(vroom["summary"]["computing_times"]["solving"].is_i64());
    let Rendered::Json(full) = outcome.render(OutputFormat::Json).unwrap() else {
        panic!("json is json");
    };
    // The plan's members sit at the top level, and the result reads back.
    for member in [
        "feasible",
        "summary",
        "routes",
        "unassigned",
        "stats",
        "matrices",
        "timings",
    ] {
        assert!(full.get(member).is_some(), "{member}");
    }
    let back: VrpResult = serde_json::from_value(full).unwrap();
    assert_eq!(back, outcome.result);
    assert_eq!(OutputFormat::parse("GeoJSON"), Some(OutputFormat::Geojson));
    assert_eq!(OutputFormat::of_extension("sol"), Some(OutputFormat::Sol));
    assert_eq!(OutputFormat::parse("xml"), None);
}

#[test]
fn a_vroom_problem_runs_on_the_network() {
    let host = Host::new();
    let text = json!({
        "vehicles": [
            {"id": 1, "profile": "car", "start": [lon(3.0), lat(3.0)], "end": [lon(3.0), lat(3.0)],
             "capacity": [3]},
            {"id": 2, "profile": "driving-car", "start": [lon(0.0), lat(0.0)], "capacity": [3]}
        ],
        "jobs": SPREAD.iter().take(5).enumerate().map(|(index, (x, y))| json!({
            "id": index + 1, "location": [lon(*x), lat(*y)], "delivery": [1], "service": 60
        })).collect::<Vec<_>>()
    })
    .to_string();
    let input = parse_vroom(&text).unwrap();
    let run_options = VroomRun {
        options: SolveOptions {
            seed: 1,
            threads: Some(1),
            max_iterations: Some(300),
            ..SolveOptions::default()
        },
        output: OutputOptions {
            geometry: true,
            ..OutputOptions::default()
        },
        ..VroomRun::default()
    };
    let outcome = run_vroom(&host, &input, &run_options, &mut |_| true).unwrap();
    assert!(validate(&outcome.problem, &outcome.solution).is_empty());
    let result = &outcome.result;
    assert!(result.plan.feasible);
    // An unknown profile falls back to the default one, and says so.
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.contains("'driving-car' is not loaded"))
    );
    assert_eq!(result.matrices.len(), 2);
    let vroom = outcome.vroom();
    let routes = vroom["routes"].as_array().unwrap();
    let mut jobs = Vec::new();
    for route in routes {
        assert!([1, 2].contains(&route["vehicle"].as_u64().unwrap()));
        assert!(route["geometry"].is_string());
        assert!(route["distance"].as_u64().unwrap() > 0);
        // VROOM's cost defaults to the travel time in seconds.
        assert_eq!(route["cost"], route["duration"]);
        for step in route["steps"].as_array().unwrap() {
            if step["type"] == "job" {
                jobs.push(step["id"].as_u64().unwrap());
                assert_eq!(step["service"], 60);
            }
        }
    }
    jobs.sort_unstable();
    assert_eq!(jobs, vec![1, 2, 3, 4, 5]);
}

#[test]
fn a_benchmark_instance_needs_no_network() {
    let text = "NAME : four\nTYPE : CVRP\nDIMENSION : 5\nCAPACITY : 2\nEDGE_WEIGHT_TYPE : EUC_2D\n\
        NODE_COORD_SECTION\n1 0 0\n2 0 10\n3 0 20\n4 10 0\n5 20 0\n\
        DEMAND_SECTION\n1 0\n2 1\n3 1\n4 1\n5 1\nDEPOT_SECTION\n1\n-1\nEOF\n";
    let instance = netweevil_vrp::io::parse_instance(text, Default::default()).unwrap();
    let options = SolveOptions {
        threads: Some(1),
        max_iterations: Some(200),
        ..SolveOptions::default()
    };
    let outcome = run_instance(&instance, &options, &mut |_| true).unwrap();
    assert_eq!(outcome.result.analysis_id.as_deref(), Some("four"));
    assert_eq!(outcome.result.plan.summary.cost, 80.0);
    assert_eq!(outcome.result.plan.summary.distance_m, 80.0);
    assert_eq!(outcome.vrplib_solution().lines().last().unwrap(), "Cost 80");
    assert_eq!(
        outcome.result.plan.routes[0].stops[0].location,
        Some([0.0, 0.0])
    );
}

#[test]
fn the_search_reports_progress_and_can_be_stopped() {
    let host = Host::new();
    let mut plan = base(json!({}));
    plan.options.max_iterations = Some(1_000_000);
    let mut calls = 0;
    let outcome = run(&host, &plan, &mut |progress| {
        calls += 1;
        progress.best_cost.is_none() || calls < 3
    })
    .unwrap();
    assert!(calls >= 1);
    assert_eq!(
        outcome.result.plan.stats.stop_reason,
        netweevil_vrp::StopReason::Cancelled
    );
    assert!(outcome.result.plan.feasible);
}

#[test]
fn bad_requests_are_explained() {
    let host = Host::new();
    let check = |value: serde_json::Value, expected: &str| {
        let error = run(&host, &base(value), &mut |_| true).unwrap_err();
        assert!(format!("{error:#}").contains(expected), "{error:#}");
    };
    check(
        json!({"fleet": {"vehicle_types": [{"type_id": "van", "depot": "nowhere"}]}}),
        "unknown depot 'nowhere'",
    );
    check(
        json!({"fleet": {"vehicle_types": [{"type_id": "van"}]}}),
        "has no vehicles",
    );
    check(
        json!({"jobs": [{"id": "x", "lon": 6.0, "lat": 53.0}, {"id": "x", "lon": 6.0, "lat": 53.0}]}),
        "listed twice",
    );
    check(
        json!({"jobs": [{"id": "x", "lon": 600.0, "lat": 53.0}]}),
        "invalid position",
    );
    check(json!({"departure_time": "noon"}), "departure_time");
    check(
        json!({"fleet": {"depots": [{"id": "hub", "lon": lon(3.0), "lat": lat(3.0)}],
            "vehicle_types": [{"type_id": "van", "depot": "hub", "profile_id": "boat"}]}}),
        "no profile 'boat'",
    );
    // Unknown members are refused rather than ignored.
    assert!(
        serde_json::from_value::<VrpRequest>(json!({
            "fleet": {"vehicle_types": [{"type_id": "van", "capcity": [3]}]}, "jobs": []
        }))
        .is_err()
    );
}
