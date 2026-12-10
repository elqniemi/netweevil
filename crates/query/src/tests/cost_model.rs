use std::sync::Arc;

use netweevil_core::{CompiledProfileBundle, TopologyBundle};
use netweevil_h3::{Resolution, SurgeConfig, WeightedCell, cell_at, compute_surge};
use serde_json::json;

use crate::{
    CostModel, CostZone, MONEY_COMPONENT, MONEY_EDGES_COMPONENT, PreparedRoutingEngine,
    RouteRequest, RouteResult, edge_traversal_factor,
};

use super::fixtures::*;

const GRID: u32 = 6;
const STEP_DEG: f64 = 0.001;
const BLOCK_M: u32 = 90;

/// A 6x6 two-way street grid with varied travel times, turn penalties
/// charged to the cost, and a toll on every seventh block.
pub(super) fn grid() -> (TopologyBundle, CompiledProfileBundle) {
    let nodes = (0..GRID * GRID)
        .map(|id| {
            (
                6.0 + f64::from(id % GRID) * STEP_DEG,
                53.0 + f64::from(id / GRID) * STEP_DEG,
            )
        })
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    let mut costs = Vec::new();
    let mut block = 0;
    for id in 0..GRID * GRID {
        let neighbours = [
            (id % GRID + 1 < GRID).then_some(id + 1),
            (id / GRID + 1 < GRID).then_some(id + GRID),
        ];
        for neighbour in neighbours.into_iter().flatten() {
            for (from, to) in [(id, neighbour), (neighbour, id)] {
                let mut edge = edge(edges.len() as u32, from, to, 100 + block, BLOCK_M);
                edge.is_toll = block % 7 == 3;
                edges.push(edge);
                costs.push(f64::from(6 + (block as u32 * 7 + from) % 11));
            }
            block += 1;
        }
    }
    let mut metrics = turn_weighted_metrics(&costs);
    metrics.turn_costs.left_penalty_s = 3.0;
    metrics.turn_costs.right_penalty_s = 2.0;
    (topology("cost-grid", &nodes, &edges), metrics)
}

pub(super) fn grid_point(id: &str, x: f64, y: f64) -> crate::LabeledPoint {
    point(id, 6.0 + x * STEP_DEG, 53.0 + y * STEP_DEG)
}

pub(super) fn model(value: serde_json::Value) -> CostModel {
    serde_json::from_value(value).expect("cost model parses")
}

fn route(
    origin: crate::LabeledPoint,
    destination: crate::LabeledPoint,
    cost_model: Option<&CostModel>,
) -> RouteRequest {
    let mut request = route_request("cost", origin, destination);
    request.snap = snap_within(150.0);
    request.returns = full_geometry();
    request.temporal.cost_model = cost_model.cloned();
    request
}

/// A rectangle in grid coordinates as a polygon ring.
pub(super) fn rectangle(west: f64, south: f64, east: f64, north: f64) -> serde_json::Value {
    let lon = |x: f64| 6.0 + x * STEP_DEG;
    let lat = |y: f64| 53.0 + y * STEP_DEG;
    json!([[
        [lon(west), lat(south)],
        [lon(east), lat(south)],
        [lon(east), lat(north)],
        [lon(west), lat(north)]
    ]])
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

/// An independent statement of a model on the grid: one rectangle zone in
/// grid coordinates with its rates, written without the resolver.
#[derive(Clone, Copy)]
struct Reference {
    per_km: f64,
    per_minute: f64,
    toll_per_km: f64,
    start_fee: f64,
    /// `[west, south, east, north]` in grid coordinates.
    zone: [f64; 4],
    cost_factor: f64,
    fare_factor: f64,
    zone_per_km: f64,
    zone_per_minute: f64,
    entry_charge: f64,
}

impl Reference {
    fn cost_model(&self, optimize: &str, breakdown: bool) -> CostModel {
        let [west, south, east, north] = self.zone;
        model(json!({
            "optimize": optimize,
            "start_fee": self.start_fee,
            "per_km": self.per_km,
            "per_minute": self.per_minute,
            "toll_per_km": self.toll_per_km,
            "value_of_time_per_hour": 18.0,
            "breakdown": breakdown,
            "zones": [{
                "id": "centre",
                "polygon": rectangle(west, south, east, north),
                "cost_factor": self.cost_factor,
                "fare_factor": self.fare_factor,
                "per_km": self.zone_per_km,
                "per_minute": self.zone_per_minute,
                "entry_charge": self.entry_charge,
            }]
        }))
    }

    fn contains(&self, lon: f64, lat: f64) -> bool {
        let (x, y) = ((lon - 6.0) / STEP_DEG, (lat - 53.0) / STEP_DEG);
        x > self.zone[0] && x < self.zone[2] && y > self.zone[1] && y < self.zone[3]
    }

    /// `(in zone, crosses into zone)` of an edge.
    fn membership(&self, topology: &TopologyBundle, edge: usize) -> (bool, bool) {
        let routing = topology.routing_edge(edge);
        let from = &topology.nodes[routing.from.0 as usize];
        let to = &topology.nodes[routing.to.0 as usize];
        (
            self.contains((from.lon() + to.lon()) / 2.0, (from.lat() + to.lat()) / 2.0),
            !self.contains(from.lon(), from.lat()) && self.contains(to.lon(), to.lat()),
        )
    }

    /// Money of a whole edge, base per-minute charge included.
    fn edge_money(
        &self,
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        edge: usize,
    ) -> f64 {
        let km = f64::from(topology.routing_edge(edge).length_m) / 1000.0;
        let minutes = metrics.edge_metrics[edge].travel_time_s().unwrap() / 60.0;
        let (inside, enters) = self.membership(topology, edge);
        let factor = if inside { self.fare_factor } else { 1.0 };
        let mut money = factor * (self.per_km * km + self.per_minute * minutes);
        if topology.edge_profile(edge).is_toll {
            money += self.toll_per_km * km;
        }
        if inside {
            money += self.zone_per_km * km + self.zone_per_minute * minutes;
        }
        if enters {
            money += self.entry_charge;
        }
        money
    }

    /// The metric a `generalized` (or, with `time_weight` zero, a
    /// `cheapest`) search minimizes, in money-weighted seconds.
    fn metrics(
        &self,
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        time_weight: f64,
        money_weight: f64,
    ) -> CompiledProfileBundle {
        let mut derived = metrics.clone();
        for edge in 0..topology.edge_count() {
            let cost = metrics.edge_metrics[edge].generalized_cost().unwrap();
            let factor = if self.membership(topology, edge).0 {
                self.cost_factor
            } else {
                1.0
            };
            derived.edge_metrics[edge].set_generalized_cost(Some(
                factor
                    * (time_weight * cost
                        + money_weight * self.edge_money(topology, metrics, edge)),
            ));
        }
        derived.turn_costs.cost_time_weight = time_weight * metrics.turn_costs.cost_time_weight
            + money_weight * self.per_minute / 60.0;
        derived
    }

    /// Money of a route result from its edges, independent of components.
    fn route_money(
        &self,
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        result: &RouteResult,
    ) -> f64 {
        let last = result.edge_path.len() - 1;
        let mut edge_time = 0.0;
        let mut money = 0.0;
        for (position, &edge) in result.edge_path.iter().enumerate() {
            let edge = edge as usize;
            let factor = edge_traversal_factor(
                edge,
                position == 0,
                position == last,
                &result.origin,
                &result.destination,
            );
            edge_time += factor * metrics.edge_metrics[edge].travel_time_s().unwrap();
            money += factor * self.edge_money(topology, metrics, edge);
        }
        let start_fee = if self.contains(result.origin.requested_lon, result.origin.requested_lat) {
            self.start_fee * self.fare_factor
        } else {
            self.start_fee
        };
        // Turn and signal delays pay the base per-minute rate.
        start_fee
            + money
            + self.per_minute * (result.summary.total_travel_time_s - edge_time) / 60.0
    }
}

fn random_reference(random: &mut Lcg) -> Reference {
    let west = random.next() * 3.0;
    let south = random.next() * 3.0;
    Reference {
        per_km: 0.2 + random.next(),
        per_minute: random.next() * 0.6,
        toll_per_km: random.next() * 4.0,
        start_fee: random.next() * 3.0,
        zone: [
            west,
            south,
            west + 1.2 + random.next() * 2.0,
            south + 1.2 + random.next() * 2.0,
        ],
        cost_factor: 0.5 + random.next() * 2.0,
        fare_factor: 0.8 + random.next() * 1.5,
        zone_per_km: random.next() * 2.0,
        zone_per_minute: random.next() * 0.5,
        entry_charge: random.next() * 1.5,
    }
}

pub(super) fn money(result: &RouteResult) -> f64 {
    result.summary.components[MONEY_COMPONENT]
}

fn assert_close(label: &str, actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= 1e-5 * expected.abs().max(1.0),
        "{label}: {actual} differs from {expected}"
    );
}

/// Without a cost model nothing changes, also after cost engines exist; a
/// `fastest` model without cost factors keeps the route and only adds money.
#[test]
fn default_results_are_unchanged() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology.clone(), &metrics);
    let pairs = [
        (0.2, 0.1, 4.8, 4.6),
        (4.0, 0.5, 0.5, 3.5),
        (2.5, 2.5, 5.0, 0.0),
    ];
    let plain = |engine: &PreparedRoutingEngine| {
        pairs
            .iter()
            .map(|&(ox, oy, dx, dy)| {
                let request = route(grid_point("o", ox, oy), grid_point("d", dx, dy), None);
                serde_json::to_string(&engine.execute_route(&request).unwrap()).unwrap()
            })
            .collect::<Vec<_>>()
    };
    let before = plain(&engine);
    let reference = random_reference(&mut Lcg(3));
    let fastest = Reference {
        cost_factor: 1.0,
        ..reference
    }
    .cost_model("fastest", false);
    for (index, &(ox, oy, dx, dy)) in pairs.iter().enumerate() {
        let request = route(
            grid_point("o", ox, oy),
            grid_point("d", dx, dy),
            Some(&fastest),
        );
        let priced = engine.execute_route(&request).unwrap();
        let mut stripped = priced.clone();
        assert!(
            stripped
                .summary
                .components
                .remove(MONEY_COMPONENT)
                .is_some()
        );
        for segment in stripped.segments.iter_mut().flatten() {
            segment.components.clear();
        }
        let mut unpriced: RouteResult = serde_json::from_str(&before[index]).unwrap();
        for segment in unpriced.segments.iter_mut().flatten() {
            segment.components.clear();
        }
        assert_eq!(
            serde_json::to_string(&stripped).unwrap(),
            serde_json::to_string(&unpriced).unwrap()
        );
    }
    engine
        .execute_route(&route(
            grid_point("o", 0.0, 0.0),
            grid_point("d", 5.0, 5.0),
            Some(&reference.cost_model("cheapest", true)),
        ))
        .unwrap();
    assert_eq!(plain(&engine), before);
}

/// Routes under `generalized` and `cheapest` models with a zone that has a
/// cost factor, a fare factor, surcharges and an entry charge, on the
/// customized hierarchy and on the exact engine, match an exact engine on
/// an independently written metric; money equals the sum over the route's
/// edges plus the per-minute charge of its turn delays.
#[test]
fn zone_models_match_an_independent_exact_reference() {
    let (topology, metrics) = grid();
    let cch = cch_engine(topology.clone(), &metrics);
    let exact = exact_engine(topology.clone(), metrics.clone());
    let span = f64::from(GRID - 1);
    let mut random = Lcg(11);
    let mut changed_routes = 0;
    for case in 0..40 {
        let reference = random_reference(&mut random);
        let origin = grid_point("o", random.next() * span, random.next() * span);
        let destination = grid_point("d", random.next() * span, random.next() * span);
        let plain = cch
            .execute_route(&route(origin.clone(), destination.clone(), None))
            .unwrap();

        // Generalized: seconds plus money at 18 per hour, 200 s per unit.
        let generalized = reference.cost_model("generalized", case % 2 == 0);
        let request = route(origin.clone(), destination.clone(), Some(&generalized));
        let expected = exact_engine(
            topology.clone(),
            reference.metrics(&topology, &metrics, 1.0, 200.0),
        )
        .execute_route(&route(origin.clone(), destination.clone(), None))
        .unwrap();
        for (name, engine) in [("cch", &cch), ("exact", &exact)] {
            let label = format!("case {case} generalized on {name}");
            let result = engine.execute_route(&request).unwrap();
            assert_close(
                &label,
                result.summary.total_generalized_cost,
                expected.summary.total_generalized_cost,
            );
            assert_close(
                &label,
                money(&result),
                reference.route_money(&topology, &metrics, &result),
            );
            changed_routes += usize::from(result.edge_path != plain.edge_path);
        }

        // Cheapest: the engine's objective is money times a network-wide
        // scale, so compare the money of the optimum.
        let cheapest = reference.cost_model("cheapest", false);
        let request = route(origin.clone(), destination.clone(), Some(&cheapest));
        let expected = exact_engine(
            topology.clone(),
            reference.metrics(&topology, &metrics, 0.0, 1.0),
        )
        .execute_route(&route(origin.clone(), destination.clone(), None))
        .unwrap();
        let weight = cch
            .cost_model_engine(&cheapest)
            .unwrap()
            .cost_model()
            .unwrap()
            .money_weight();
        for (name, engine) in [("cch", &cch), ("exact", &exact)] {
            let label = format!("case {case} cheapest on {name}");
            let result = engine.execute_route(&request).unwrap();
            assert_close(
                &label,
                result.summary.total_generalized_cost / weight,
                expected.summary.total_generalized_cost,
            );
            assert_close(
                &label,
                money(&result),
                reference.route_money(&topology, &metrics, &result),
            );
        }
    }
    assert!(changed_routes > 10, "only {changed_routes} routes changed");
}

/// The breakdown parts sum to the total, and the total equals that of the
/// same model without a breakdown.
#[test]
fn breakdown_parts_sum_to_the_total() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let reference = random_reference(&mut Lcg(5));
    let request = |breakdown| {
        let mut request = route(
            grid_point("o", 0.3, 0.2),
            grid_point("d", 4.7, 4.9),
            Some(&reference.cost_model("generalized", breakdown)),
        );
        request.returns.segment_rows = true;
        request
    };
    let lean = engine.execute_route(&request(false)).unwrap();
    let detailed = engine.execute_route(&request(true)).unwrap();
    assert_eq!(lean.edge_path, detailed.edge_path);
    let components = &detailed.summary.components;
    let parts = [
        "money_start_fee",
        "money_distance",
        "money_time",
        "money_toll",
        "money_zone.centre",
    ];
    assert_eq!(components.keys().map(String::as_str).collect::<Vec<_>>(), {
        let mut names = parts.to_vec();
        names.push(MONEY_COMPONENT);
        names.sort_unstable();
        names
    });
    let sum = parts.iter().map(|part| components[*part]).sum::<f64>();
    assert_eq!(sum, components[MONEY_COMPONENT]);
    assert_close("lean total", money(&lean), sum);
    assert!(components["money_distance"] > 0.0 && components["money_time"] > 0.0);
    assert_eq!(
        lean.summary.components.keys().collect::<Vec<_>>(),
        [MONEY_COMPONENT]
    );
    // Segment money sums to the total without the start fee and the
    // per-minute charge of turn delays.
    let segments = detailed.segments.as_ref().expect("segment rows");
    let segment_money = segments
        .iter()
        .map(|segment| segment.components[MONEY_COMPONENT])
        .sum::<f64>();
    let turn_time = detailed.summary.total_travel_time_s
        - segments
            .iter()
            .map(|segment| segment.travel_time_s)
            .sum::<f64>();
    assert_close(
        "segments",
        segment_money + components["money_start_fee"] + reference.per_minute * turn_time / 60.0,
        sum,
    );
}

/// Matrix cells and OD pairs under a model equal the pairwise routes.
#[test]
fn matrices_and_od_batches_price_like_routes() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let reference = random_reference(&mut Lcg(8));
    let cost_model = reference.cost_model("generalized", false);
    let sources = vec![
        grid_point("a", 0.0, 0.2),
        grid_point("b", 2.4, 2.6),
        grid_point("c", 5.0, 4.0),
    ];
    let targets = vec![
        grid_point("x", 4.6, 0.3),
        grid_point("y", 1.0, 5.0),
        grid_point("z", 2.6, 2.4),
    ];
    let mut origins = point_set(sources.clone());
    origins.snap = snap_within(150.0);
    origins.temporal.cost_model = Some(cost_model.clone());
    let mut destinations = point_set(targets.clone());
    destinations.snap = snap_within(150.0);
    let matrix = engine.execute_matrix(&origins, &destinations).unwrap();
    let mut pairs = Vec::new();
    for (row, origin) in sources.iter().enumerate() {
        for (column, destination) in targets.iter().enumerate() {
            let expected = engine
                .execute_route(&route(
                    origin.clone(),
                    destination.clone(),
                    Some(&cost_model),
                ))
                .unwrap();
            let cell = &matrix.cells[row * targets.len() + column];
            assert_close(
                "cell cost",
                cell.total_generalized_cost.unwrap(),
                expected.summary.total_generalized_cost,
            );
            assert_close(
                "cell money",
                cell.components[MONEY_COMPONENT],
                money(&expected),
            );
            assert_eq!(
                cell.components.keys().collect::<Vec<_>>(),
                [MONEY_COMPONENT]
            );
            pairs.push((
                od_pair(
                    &format!("{row}-{column}"),
                    origin.clone(),
                    destination.clone(),
                ),
                money(&expected),
            ));
        }
    }
    let mut document = od_pairs(pairs.iter().map(|(pair, _)| pair.clone()).collect());
    document.snap = snap_within(150.0);
    document.temporal.cost_model = Some(cost_model.clone());
    let od = engine.execute_od(&document).unwrap();
    for (pair, (_, expected)) in od.pairs.iter().zip(&pairs) {
        assert_close("pair money", pair.components[MONEY_COMPONENT], *expected);
    }

    // Both matrix sides may carry the model, but not different ones.
    destinations.temporal.cost_model = Some(cost_model);
    assert!(engine.execute_matrix(&origins, &destinations).is_ok());
    destinations.temporal.cost_model = Some(reference.cost_model("cheapest", false));
    assert!(engine.execute_matrix(&origins, &destinations).is_err());
}

/// The lean matrix returns the optimized cost, time, distance and money of
/// every pair, equal to the matrix endpoint.
#[test]
fn cost_matrix_matches_the_matrix_endpoint() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let reference = random_reference(&mut Lcg(21));
    let mut random = Lcg(4);
    let span = f64::from(GRID - 1);
    let mut points = |prefix: &str, count: usize| {
        (0..count)
            .map(|index| {
                grid_point(
                    &format!("{prefix}{index}"),
                    random.next() * span,
                    random.next() * span,
                )
            })
            .collect::<Vec<_>>()
    };
    let sources = points("o", 7);
    let targets = points("d", 9);
    for cost_model in [
        None,
        Some(reference.cost_model("generalized", false)),
        Some(reference.cost_model("cheapest", true)),
    ] {
        let lean = engine
            .cost_matrix(&crate::CostMatrixRequest {
                origins: &sources,
                destinations: &targets,
                snap: snap_within(150.0),
                cost_model: cost_model.as_ref(),
            })
            .unwrap();
        assert_eq!((lean.rows, lean.columns), (7, 9));
        assert_eq!(lean.money.is_some(), cost_model.is_some());
        let mut origins = point_set(sources.clone());
        origins.snap = snap_within(150.0);
        origins.temporal.cost_model = cost_model.clone();
        let mut destinations = point_set(targets.clone());
        destinations.snap = snap_within(150.0);
        let matrix = engine.execute_matrix(&origins, &destinations).unwrap();
        for (index, cell) in matrix.cells.iter().enumerate() {
            assert_close(
                "cost",
                lean.cost[index],
                cell.total_generalized_cost.unwrap(),
            );
            assert_close(
                "time",
                lean.time_s[index],
                cell.total_travel_time_s.unwrap(),
            );
            assert_close(
                "distance",
                lean.distance_m[index],
                cell.total_distance_m.unwrap() as f64,
            );
            if let Some(money) = &lean.money {
                assert_close("money", money[index], cell.components[MONEY_COMPONENT]);
            }
        }
    }
}

/// Engines are cached by model: an equal model reuses the customized
/// engine, any change in the model builds another.
#[test]
fn cost_engines_are_cached_by_model() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let reference = random_reference(&mut Lcg(2));
    let first = engine
        .cost_model_engine(&reference.cost_model("generalized", false))
        .unwrap();
    let again = engine
        .cost_model_engine(&reference.cost_model("generalized", false))
        .unwrap();
    assert!(Arc::ptr_eq(&first, &again));
    for other in [
        reference.cost_model("cheapest", false),
        reference.cost_model("generalized", true),
        Reference {
            entry_charge: reference.entry_charge + 0.5,
            ..reference
        }
        .cost_model("generalized", false),
    ] {
        assert!(!Arc::ptr_eq(
            &first,
            &engine.cost_model_engine(&other).unwrap()
        ));
    }
    assert!(Arc::ptr_eq(
        &first,
        &engine
            .cost_model_engine(&reference.cost_model("generalized", false))
            .unwrap()
    ));
}

/// `min_cost_scale` bounds how far the objective undercuts the base
/// metric: one for surcharges and factors of at least one, the discount
/// for a discounted zone, and every route's objective respects it.
#[test]
fn min_cost_scale_bounds_the_objective_from_below() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let scale = |cost_model: &CostModel| {
        engine
            .cost_model_engine(cost_model)
            .unwrap()
            .cost_model()
            .unwrap()
            .min_cost_scale()
    };
    let zone = |factor: f64| {
        model(json!({"zones": [{
            "id": "z", "polygon": rectangle(1.2, 1.2, 3.8, 3.8), "cost_factor": factor
        }]}))
    };
    assert_eq!(scale(&model(json!({"per_km": 1.0}))), 1.0);
    assert_eq!(scale(&zone(2.5)), 1.0);
    assert_eq!(scale(&zone(0.25)), 0.25);
    let generalized = model(json!({
        "optimize": "generalized", "per_km": 0.4, "per_minute": 0.3,
        "value_of_time_per_hour": 20.0
    }));
    assert!(scale(&generalized) > 1.0);

    let mut random = Lcg(17);
    let span = f64::from(GRID - 1);
    for cost_model in [
        zone(0.25),
        random_reference(&mut random).cost_model("cheapest", false),
    ] {
        let scale = scale(&cost_model);
        for _ in 0..20 {
            let origin = grid_point("o", random.next() * span, random.next() * span);
            let destination = grid_point("d", random.next() * span, random.next() * span);
            let base = engine
                .execute_route(&route(origin.clone(), destination.clone(), None))
                .unwrap();
            let priced = engine
                .execute_route(&route(origin, destination, Some(&cost_model)))
                .unwrap();
            assert!(
                priced.summary.total_generalized_cost
                    >= scale * base.summary.total_generalized_cost - 1e-9,
                "objective {} undercuts {scale} x {}",
                priced.summary.total_generalized_cost,
                base.summary.total_generalized_cost
            );
        }
    }
}

/// Entry charges are due per crossing into the zone and not for a start
/// inside it; a high charge keeps through routes out of the zone.
#[test]
fn entry_charges_apply_per_crossing() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let charged = |charge: f64| {
        model(json!({
            "optimize": "cheapest", "per_km": 1.0,
            "zones": [{"id": "ring", "polygon": rectangle(1.5, -0.5, 3.5, 5.5),
                       "entry_charge": charge}]
        }))
    };
    let distance_money = |result: &RouteResult| result.summary.total_distance_m as f64 / 1000.0;
    // West to east must cross the band once.
    let across = engine
        .execute_route(&route(
            grid_point("o", 0.0, 2.0),
            grid_point("d", 5.0, 2.0),
            Some(&charged(4.0)),
        ))
        .unwrap();
    assert_close(
        "one crossing",
        money(&across),
        distance_money(&across) + 4.0,
    );
    // Starting inside pays nothing, also when leaving.
    let leaving = engine
        .execute_route(&route(
            grid_point("o", 2.5, 2.0),
            grid_point("d", 5.0, 2.0),
            Some(&charged(4.0)),
        ))
        .unwrap();
    assert_close("start inside", money(&leaving), distance_money(&leaving));
    // A box in the middle: the direct street crosses it, the charge makes
    // the detour around it cheaper.
    let boxed = |charge: f64| {
        model(json!({
            "optimize": "cheapest", "per_km": 1.0,
            "zones": [{"id": "box", "polygon": rectangle(1.5, 1.5, 3.5, 3.5),
                       "entry_charge": charge}]
        }))
    };
    let request = |charge| {
        route(
            grid_point("o", 0.0, 2.0),
            grid_point("d", 5.0, 2.0),
            Some(&boxed(charge)),
        )
    };
    let through = engine.execute_route(&request(0.01)).unwrap();
    let around = engine.execute_route(&request(4.0)).unwrap();
    assert_close("through", money(&through), distance_money(&through) + 0.01);
    assert_close("around", money(&around), distance_money(&around));
    assert!(around.summary.total_distance_m > through.summary.total_distance_m);
}

fn cells_covering(points: &[(f64, f64)]) -> Vec<netweevil_h3::CellIndex> {
    let mut cells = points
        .iter()
        .map(|&(x, y)| cell_at(6.0 + x * STEP_DEG, 53.0 + y * STEP_DEG, Resolution::Ten).unwrap())
        .collect::<Vec<_>>();
    cells.sort_unstable();
    cells.dedup();
    cells
}

/// A surge balance is a zone source: its multipliers are the fare factors
/// of the cells, the same as an inline cell zone with those values, and a
/// trip that stays in one surge cell costs the flat fare times the
/// multiplier, which is how dispatch prices it. (Turn delays pay the base
/// per-minute rate, so the grid has none here.)
#[test]
fn surge_cells_act_as_fare_zones() {
    let (topology, mut metrics) = grid();
    metrics.turn_costs.left_penalty_s = 0.0;
    metrics.turn_costs.right_penalty_s = 0.0;
    let engine = cch_engine(topology.clone(), &metrics);
    // Demand everywhere on the grid at resolution 7, no supply.
    let demand = (0..GRID * GRID)
        .map(|id| {
            let (x, y) = (f64::from(id % GRID), f64::from(id / GRID));
            WeightedCell {
                cell: cell_at(6.0 + x * STEP_DEG, 53.0 + y * STEP_DEG, Resolution::Seven).unwrap(),
                weight: 2.0,
            }
        })
        .collect::<Vec<_>>();
    let config = SurgeConfig {
        smoothing_rings: 0,
        max_multiplier: 5.0,
        ..SurgeConfig::default()
    };
    let cells = compute_surge(&demand, &[], &config).unwrap();
    assert!(cells.iter().all(|cell| cell.multiplier > 1.0));
    let rates = CostModel {
        start_fee: 2.5,
        per_km: 1.1,
        per_minute: 0.4,
        ..CostModel::default()
    };
    let surge_model = CostModel {
        zones: vec![
            serde_json::from_value(json!({
                "id": "surge",
                "surge": {"demand": demand, "config": config},
            }))
            .unwrap(),
        ],
        ..rates.clone()
    };
    let cell_model = CostModel {
        zones: vec![CostZone::from_surge("surge", &cells)],
        ..rates.clone()
    };
    let request = |cost_model: &CostModel| {
        route(
            grid_point("o", 0.2, 0.3),
            grid_point("d", 4.4, 3.8),
            Some(cost_model),
        )
    };
    let surged = engine.execute_route(&request(&surge_model)).unwrap();
    let from_cells = engine.execute_route(&request(&cell_model)).unwrap();
    assert_eq!(money(&surged), money(&from_cells));

    let index = netweevil_h3::SurgeIndex::new(&cells, &config);
    let multiplier = index.multiplier_at(surged.origin.requested_lon, surged.origin.requested_lat);
    let uniform = cells.iter().all(|cell| cell.multiplier == multiplier);
    assert!(uniform, "the grid lies in cells of one multiplier");
    assert_close(
        "surged fare",
        money(&surged),
        rates.flat_fare(
            surged.summary.total_distance_m as f64,
            surged.summary.total_travel_time_s,
        ) * multiplier,
    );

    // Dispatch with the same model meters the trip along the route.
    let dispatch: crate::DispatchRequest = serde_json::from_value(json!({
        "vehicles": [{"id": "v", "lon": 6.0001, "lat": 53.0001, "vehicle_type": "van"}],
        "requests": [{
            "id": "r",
            "pickup": {"lon": surged.origin.requested_lon, "lat": surged.origin.requested_lat},
            "dropoff": {"lon": surged.destination.requested_lon,
                        "lat": surged.destination.requested_lat}
        }],
        "pricing": {"minimum_fare": 1.0, "vehicle_type_factors": {"van": 1.5}},
        "cost_model": surge_model,
        "snap": {"max_distance_m": 150.0}
    }))
    .unwrap();
    let dispatched = crate::execute_dispatch(&engine, &dispatch).unwrap();
    assert_close(
        "dispatch fare",
        dispatched.assignments[0].fare.unwrap(),
        money(&surged) * 1.5,
    );
}

/// Cell zones take per-cell values for the field `value_as` names; edges
/// are in the cell of their midpoint, at any mix of resolutions.
#[test]
fn cell_zones_weigh_edges_by_their_midpoint_cell() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology.clone(), &metrics);
    let cells = cells_covering(&[(2.5, 2.0), (2.5, 3.0), (3.0, 2.5), (2.0, 2.5)]);
    let values = cells
        .iter()
        .enumerate()
        .map(|(index, cell)| (*cell, 0.5 + index as f64))
        .collect::<Vec<_>>();
    let cost_model = model(json!({
        "per_km": 1.0,
        "zones": [{
            "id": "cells",
            "cells": values.iter().map(|(cell, value)| json!({"cell": cell.to_string(), "weight": value})).collect::<Vec<_>>(),
            "value_as": "per_km",
        }]
    }));
    let derived = engine.cost_model_engine(&cost_model).unwrap();
    let column = derived
        .metrics()
        .components
        .iter()
        .find(|component| component.name == MONEY_EDGES_COMPONENT)
        .expect("money column");
    let mut in_zone = 0;
    for edge in 0..topology.edge_count() {
        let (lon, lat) = netweevil_h3::edge_midpoint(&topology, edge);
        let cell = cell_at(lon, lat, Resolution::Ten).unwrap();
        let surcharge = values
            .iter()
            .find(|(known, _)| *known == cell)
            .map_or(0.0, |(_, value)| *value);
        in_zone += usize::from(surcharge > 0.0);
        let km = f64::from(BLOCK_M) / 1000.0;
        assert_close(
            "edge money",
            f64::from(column.edge_values[edge]),
            (1.0 + surcharge) * km,
        );
    }
    assert!(in_zone > 0);
    assert_eq!(derived.cost_model().unwrap().zone_edge_counts(), [in_zone]);
}

/// Malformed models and unsupported request types are rejected.
#[test]
fn invalid_models_are_rejected() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let polygon = rectangle(1.0, 1.0, 2.0, 2.0);
    for (value, message) in [
        (json!({"per_km": -1.0}), "per_km"),
        (
            json!({"optimize": "generalized", "per_km": 1.0}),
            "value_of_time",
        ),
        (json!({"optimize": "cheapest"}), "needs a rate"),
        (json!({"zones": [{"id": "a"}]}), "exactly one"),
        (
            json!({"zones": [{"id": "a", "polygon": polygon, "cost_factor": 0.0}]}),
            "cost_factor",
        ),
        (
            json!({"zones": [{"id": "a", "polygon": polygon}, {"id": "a", "polygon": polygon}]}),
            "more than once",
        ),
        (
            json!({"zones": [{"id": "a", "layer": {"layer_id": "stored"}}]}),
            "stored layer",
        ),
    ] {
        let error = engine
            .cost_model_engine(&model(value.clone()))
            .err()
            .unwrap_or_else(|| panic!("{value} is accepted"));
        assert!(format!("{error:#}").contains(message), "{value}: {error:#}");
    }
    assert!(serde_json::from_value::<CostModel>(json!({"per_kilometre": 1.0})).is_err());

    let service_area: crate::ServiceAreaRequest = serde_json::from_value(json!({
        "analysis_id": "cost",
        "origins": [{"id": "a", "lon": 6.0, "lat": 53.0}],
        "thresholds": [{"limit": 100.0, "metric": "travel_time_s"}],
        "cost_model": {"per_km": 1.0},
    }))
    .unwrap();
    let error = engine.execute_service_area(&service_area).unwrap_err();
    assert!(error.to_string().contains("not supported by service area"));
}

/// A stored layer is inlined by the caller that owns the layer store.
#[test]
fn layer_zones_inline_to_cells() {
    let cells = cells_covering(&[(2.5, 2.0)]);
    let mut cost_model = model(json!({
        "zones": [{"id": "a", "layer": {"layer_id": "fees", "column": "fee"},
                   "value_as": "entry_charge"}]
    }));
    assert!(cost_model.has_layer_references());
    cost_model
        .inline_layers(|layer, column| {
            assert_eq!((layer, column), ("fees", Some("fee")));
            Ok(vec![WeightedCell {
                cell: cells[0],
                weight: 3.0,
            }])
        })
        .unwrap();
    assert!(!cost_model.has_layer_references());
    assert_eq!(cost_model.zones[0].cells[0].weight, 3.0);
    cost_model.validate().unwrap();

    let mut unvalued = model(json!({
        "zones": [{"id": "a", "layer": {"layer_id": "fees", "column": "fee"}}]
    }));
    assert!(unvalued.inline_layers(|_, _| Ok(Vec::new())).is_err());
}

/// The cost models under `examples/` parse and validate.
#[test]
fn example_cost_models_are_valid() {
    let examples = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let file = crate::load_cost_model(examples.join("cost_models/city_zone.json")).unwrap();
    file.validate().unwrap();
    assert_eq!(file.zones[0].entry_charge, 4.0);
    for body in ["api/route_cost_model.json", "api/dispatch_cost_model.json"] {
        let body: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(examples.join(body)).unwrap()).unwrap();
        model(body["request"]["cost_model"].clone())
            .validate()
            .unwrap();
    }
    let dispatch: crate::DispatchRequest = serde_json::from_value(
        serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(examples.join("api/dispatch_cost_model.json")).unwrap(),
        )
        .unwrap()["request"]
            .clone(),
    )
    .unwrap();
    assert!(dispatch.cost_model.is_some());
}

/// `pareto` on the edge-accrued money runs on the model's metric; every
/// route of the frontier reports its total money.
#[test]
fn pareto_routes_report_money() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let reference = random_reference(&mut Lcg(11));
    let mut request = route(
        grid_point("o", 0.3, 0.2),
        grid_point("d", 4.7, 4.9),
        Some(&reference.cost_model("fastest", false)),
    );
    request.temporal.pareto = Some(crate::ParetoRouteOptions {
        component: crate::MONEY_EDGES_COMPONENT.to_string(),
        max_routes: 8,
        max_labels_per_state: 64,
    });
    let result = engine.execute_route(&request).unwrap();
    let frontier = std::iter::once(&result.summary)
        .chain(result.alternatives.iter().map(|route| &route.summary))
        .map(|summary| (summary.total_generalized_cost, summary.components["money"]))
        .collect::<Vec<_>>();
    assert!(frontier.len() > 1);
    assert!(frontier.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    assert!(frontier.iter().all(|(_, money)| *money > 0.0));
}

/// The label search of `pareto` and `constraints` must route between the
/// same snap candidates as the hierarchy: its cheapest route is the plain
/// route of the request, not a cheaper route from another street nearby.
#[test]
fn pareto_primary_route_is_the_plain_route() {
    let (topology, mut metrics) = grid();
    // A component that the cost does not count: only the frontier sees it.
    let exposure = (0..topology.edge_count())
        .map(|edge| (edge * 5 % 13) as f32)
        .collect::<Vec<_>>();
    metrics
        .components
        .push(cost_component("exposure", &exposure));
    let engine = cch_engine(topology, &metrics);
    let mut random = Lcg(29);
    let mut coordinate = || random.next() * 5.0;
    let mut compared = 0;
    for _ in 0..60 {
        let origin = grid_point("o", coordinate(), coordinate());
        let destination = grid_point("d", coordinate(), coordinate());
        let mut request = route(origin, destination, None);
        let plain = engine.execute_route(&request).unwrap();
        request.temporal.pareto = Some(crate::ParetoRouteOptions {
            component: "exposure".to_string(),
            max_routes: 8,
            max_labels_per_state: 256,
        });
        let frontier = engine.execute_route(&request).unwrap();
        assert_close(
            "pareto primary cost",
            frontier.summary.total_generalized_cost,
            plain.summary.total_generalized_cost,
        );
        assert_eq!(
            frontier.origin.snapped_edge_id,
            plain.origin.snapped_edge_id
        );
        assert_eq!(
            frontier.destination.snapped_edge_id,
            plain.destination.snapped_edge_id
        );
        request.temporal.pareto = None;
        request.temporal.constraints = vec![crate::ComponentConstraint {
            component: "exposure".to_string(),
            max_value: 1.0e9,
        }];
        let constrained = engine.execute_route(&request).unwrap();
        assert_close(
            "constrained cost",
            constrained.summary.total_generalized_cost,
            plain.summary.total_generalized_cost,
        );
        compared += 1;
    }
    assert_eq!(compared, 60);
}
