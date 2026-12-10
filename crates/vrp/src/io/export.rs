//! Plans as CVRPLIB solution text, a flat CSV of stops and GeoJSON, and
//! the readers that turn the first two back into routes.

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::io::plan::{Plan, StopType};
use crate::model::{InitialRoute, Stop, VrpProblem};

/// Number of a stop in solution files: depots come first, then clients,
/// then the pickup and delivery of each shipment. With one depot a
/// client's number is its position counted from 1, which is the CVRPLIB
/// convention; a reload is written as its depot's number, as PyVRP does.
fn stop_number(problem: &VrpProblem, stop: Stop) -> usize {
    let depots = problem.depots.len().max(1);
    match stop {
        Stop::Client(index) => depots + index,
        Stop::Pickup(index) => depots + problem.clients.len() + 2 * index,
        Stop::Delivery(index) => depots + problem.clients.len() + 2 * index + 1,
    }
}

fn number_stop(problem: &VrpProblem, number: usize) -> Result<Option<Stop>> {
    let depots = problem.depots.len().max(1);
    if number < depots {
        return Ok(None);
    }
    let index = number - depots;
    if index < problem.clients.len() {
        return Ok(Some(Stop::Client(index)));
    }
    let index = index - problem.clients.len();
    ensure!(
        index < 2 * problem.shipments.len(),
        "stop number {number} is out of range"
    );
    Ok(Some(if index.is_multiple_of(2) {
        Stop::Pickup(index / 2)
    } else {
        Stop::Delivery(index / 2)
    }))
}

/// Writes `Route #k: ...` lines and a `Cost` line. `cost` is written as
/// given, so the caller decides whether it is the objective or the
/// distance.
pub fn write_vrplib_solution(problem: &VrpProblem, plan: &Plan, cost: f64) -> String {
    let mut text = String::new();
    for (index, route) in plan.routes.iter().enumerate() {
        text.push_str(&format!("Route #{}:", index + 1));
        for stop in &route.stops {
            let number = match stop.kind {
                StopType::Job => stop_number(problem, Stop::Client(stop.job.unwrap_or(0))),
                StopType::Pickup => stop_number(problem, Stop::Pickup(stop.shipment.unwrap_or(0))),
                StopType::Delivery => {
                    stop_number(problem, Stop::Delivery(stop.shipment.unwrap_or(0)))
                }
                StopType::Reload => stop.depot.unwrap_or(0),
                StopType::Start | StopType::End | StopType::Break => continue,
            };
            text.push_str(&format!(" {number}"));
        }
        text.push('\n');
    }
    text.push_str(&format!("Cost {cost}\n"));
    text
}

/// A solution file read against its problem.
#[derive(Debug, Clone, PartialEq)]
pub struct SolutionFile {
    /// One entry per route. Routes are assigned to vehicle types in
    /// order: the first routes to the first type, up to its count.
    pub routes: Vec<InitialRoute>,
    pub cost: Option<f64>,
}

fn assign_vehicle_types(problem: &VrpProblem, routes: Vec<Vec<Stop>>) -> Vec<InitialRoute> {
    let mut slots = problem
        .vehicle_types
        .iter()
        .enumerate()
        .flat_map(|(index, vehicle)| std::iter::repeat_n(index, vehicle.count));
    routes
        .into_iter()
        .map(|stops| InitialRoute {
            vehicle_type: slots.next().unwrap_or(0),
            stops,
        })
        .collect()
}

/// Reads a CVRPLIB or PyVRP solution file. Depot numbers inside a route
/// (reloads) are dropped: the solver places reloads itself.
pub fn read_vrplib_solution(text: &str, problem: &VrpProblem) -> Result<SolutionFile> {
    let mut routes = Vec::new();
    let mut cost = None;
    for line in text.lines().map(str::trim) {
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("route") {
            let (_, stops) = rest.split_once(':').context("route line without ':'")?;
            let mut route = Vec::new();
            for token in stops.split_whitespace() {
                let number: usize = token
                    .parse()
                    .with_context(|| format!("bad stop number '{token}'"))?;
                if let Some(stop) = number_stop(problem, number)? {
                    route.push(stop);
                }
            }
            routes.push(route);
        } else if let Some(rest) = lower.strip_prefix("cost") {
            cost = Some(
                rest.trim_start_matches(':')
                    .trim()
                    .parse::<f64>()
                    .context("bad cost")?,
            );
        }
    }
    Ok(SolutionFile {
        routes: assign_vehicle_types(problem, routes),
        cost,
    })
}

fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

/// Header of [`write_stops_csv`].
pub const STOPS_CSV_HEADER: &str = "route,vehicle,vehicle_type,sequence,type,id,x,y,arrival_s,start_s,departure_s,waiting_s,service_s,distance_m,travel_time_s,money,load";

/// One row per stop of every route, then one row per unassigned job
/// with an empty `route` and its reason in `type`. `x` and `y` are the
/// stop's position (longitude and latitude on a map); `load` holds the
/// load dimensions separated by `|`.
pub fn write_stops_csv(plan: &Plan) -> String {
    let mut text = String::from(STOPS_CSV_HEADER);
    text.push('\n');
    let number = |value: Option<f64>| value.map(|value| value.to_string()).unwrap_or_default();
    for (index, route) in plan.routes.iter().enumerate() {
        for (sequence, stop) in route.stops.iter().enumerate() {
            let load = stop
                .load
                .iter()
                .map(f64::to_string)
                .collect::<Vec<_>>()
                .join("|");
            let row = [
                (index + 1).to_string(),
                csv_field(&route.vehicle),
                csv_field(&route.vehicle_type),
                sequence.to_string(),
                stop.kind.as_str().to_owned(),
                csv_field(&stop.id),
                number(stop.location.map(|at| at[0])),
                number(stop.location.map(|at| at[1])),
                stop.arrival_s.to_string(),
                stop.start_s.to_string(),
                stop.departure_s.to_string(),
                stop.waiting_s.to_string(),
                stop.service_s.to_string(),
                stop.distance_m.to_string(),
                stop.travel_time_s.to_string(),
                number(stop.money),
                load,
            ];
            text.push_str(&row.join(","));
            text.push('\n');
        }
    }
    for entry in &plan.unassigned {
        let row = [
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            format!("unassigned:{}", entry.reason.as_str()),
            csv_field(&entry.id),
            number(entry.location.map(|at| at[0])),
            number(entry.location.map(|at| at[1])),
        ];
        text.push_str(&row.join(","));
        text.push_str(&",".repeat(STOPS_CSV_HEADER.split(',').count() - row.len()));
        text.push('\n');
    }
    text
}

fn csv_row(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(std::mem::take(&mut field)),
            _ => field.push(c),
        }
    }
    fields.push(field);
    fields
}

/// Reads the routes of a stops CSV back as stop orders, matching `id`
/// against the names of the problem's clients and shipments. Only the
/// `route`, `vehicle_type`, `type` and `id` columns are needed; rows
/// must be in visit order.
pub fn read_stops_csv(text: &str, problem: &VrpProblem) -> Result<Vec<InitialRoute>> {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let header = csv_row(lines.next().context("empty file")?);
    let column = |name: &str| {
        header
            .iter()
            .position(|field| field.trim() == name)
            .with_context(|| format!("missing column '{name}'"))
    };
    let (route_at, kind_at, id_at) = (column("route")?, column("type")?, column("id")?);
    let type_at = column("vehicle_type").ok();
    let type_index = |name: &str| {
        problem
            .vehicle_types
            .iter()
            .position(|vehicle| vehicle.name == name)
    };
    let client = |id: &str| {
        (0..problem.clients.len()).find(|index| crate::io::plan::client_id(problem, *index) == id)
    };
    let shipment = |id: &str| {
        (0..problem.shipments.len())
            .find(|index| crate::io::plan::shipment_id(problem, *index) == id)
    };
    let mut routes: Vec<(String, InitialRoute)> = Vec::new();
    for line in lines {
        let fields = csv_row(line);
        let get = |at: usize| fields.get(at).map(String::as_str).unwrap_or("");
        let route = get(route_at);
        if route.is_empty() {
            continue;
        }
        let id = get(id_at);
        let stop = match StopType::parse(get(kind_at)) {
            Some(StopType::Job) => {
                Stop::Client(client(id).with_context(|| format!("unknown job '{id}'"))?)
            }
            Some(StopType::Pickup) => {
                Stop::Pickup(shipment(id).with_context(|| format!("unknown shipment '{id}'"))?)
            }
            Some(StopType::Delivery) => {
                Stop::Delivery(shipment(id).with_context(|| format!("unknown shipment '{id}'"))?)
            }
            Some(_) => {
                if routes.last().is_none_or(|(name, _)| name != route) {
                    let vehicle_type = type_at.and_then(|at| type_index(get(at))).unwrap_or(0);
                    routes.push((
                        route.to_owned(),
                        InitialRoute {
                            vehicle_type,
                            stops: Vec::new(),
                        },
                    ));
                }
                continue;
            }
            None => bail!("unknown stop type '{}'", get(kind_at)),
        };
        if routes.last().is_none_or(|(name, _)| name != route) {
            let vehicle_type = type_at.and_then(|at| type_index(get(at))).unwrap_or(0);
            routes.push((
                route.to_owned(),
                InitialRoute {
                    vehicle_type,
                    stops: Vec::new(),
                },
            ));
        }
        routes.last_mut().expect("route exists").1.stops.push(stop);
    }
    Ok(routes.into_iter().map(|(_, route)| route).collect())
}

/// A GeoJSON `FeatureCollection`: one `LineString` per route (its
/// geometry when the plan has one, straight lines between its stops
/// otherwise), one `Point` per stop and one per unassigned job. Stops
/// without a position are left out. Features carry `feature_type` of
/// `route`, `stop` or `unassigned`.
pub fn plan_geojson(plan: &Plan) -> Value {
    let mut features = Vec::new();
    for (index, route) in plan.routes.iter().enumerate() {
        let line: Vec<[f64; 2]> = match &route.geometry {
            Some(geometry) => geometry.clone(),
            None => route
                .stops
                .iter()
                .filter_map(|stop| stop.location)
                .collect(),
        };
        if line.len() >= 2 {
            features.push(json!({
                "type": "Feature",
                "geometry": {"type": "LineString", "coordinates": line},
                "properties": {
                    "feature_type": "route",
                    "route": index + 1,
                    "vehicle": route.vehicle,
                    "vehicle_type": route.vehicle_type,
                    "profile": route.profile,
                    "distance_m": route.distance_m,
                    "duration_s": route.duration_s,
                    "travel_time_s": route.travel_time_s,
                    "service_s": route.service_s,
                    "waiting_s": route.waiting_s,
                    "start_s": route.start_s,
                    "end_s": route.end_s,
                    "trips": route.trips,
                    "stop_count": route.stop_count,
                    "delivery": route.delivery,
                    "pickup": route.pickup,
                    "money": route.money,
                    "cost": route.cost,
                    "routed_geometry": route.geometry.is_some(),
                },
            }));
        }
        for (sequence, stop) in route.stops.iter().enumerate() {
            let Some(location) = stop.location else {
                continue;
            };
            features.push(json!({
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": location},
                "properties": {
                    "feature_type": "stop",
                    "route": index + 1,
                    "vehicle": route.vehicle,
                    "sequence": sequence,
                    "type": stop.kind.as_str(),
                    "id": stop.id,
                    "arrival_s": stop.arrival_s,
                    "start_s": stop.start_s,
                    "departure_s": stop.departure_s,
                    "waiting_s": stop.waiting_s,
                    "service_s": stop.service_s,
                    "load": stop.load,
                    "distance_m": stop.distance_m,
                    "travel_time_s": stop.travel_time_s,
                    "money": stop.money,
                },
            }));
        }
    }
    for entry in &plan.unassigned {
        let Some(location) = entry.location else {
            continue;
        };
        features.push(json!({
            "type": "Feature",
            "geometry": {"type": "Point", "coordinates": location},
            "properties": {
                "feature_type": "unassigned",
                "type": entry.kind,
                "id": entry.id,
                "reason": entry.reason.as_str(),
            },
        }));
    }
    json!({
        "type": "FeatureCollection",
        "features": features,
        "summary": plan.summary,
        "feasible": plan.feasible,
    })
}
