//! VRPLIB instance and solution format, as used by CVRPLIB and PyVRP.

use anyhow::{Context, Result, bail, ensure};
use rustc_hash::FxHashMap;

use crate::io::{Instance, Rounding, euclidean};
use crate::model::{
    Client, Depot, Matrix, Profile, Shipment, ShipmentStop, TimeWindow, VehicleType, VrpProblem,
};

fn numbers(line: &str) -> Result<Vec<f64>> {
    line.split_whitespace()
        .map(|token| {
            token
                .parse::<f64>()
                .with_context(|| format!("expected a number, got '{token}'"))
        })
        .collect()
}

/// Parses a VRPLIB instance, including the sections of PyVRP's dialect.
///
/// Understood: `NODE_COORD_SECTION` with `EUC_2D` weights, explicit
/// `EDGE_WEIGHT_SECTION` matrices (`FULL_MATRIX`, `LOWER_ROW`,
/// `LOWER_DIAG_ROW`, `UPPER_ROW`, `UPPER_DIAG_ROW`), and per node
/// `DEMAND_SECTION`, `BACKHAUL_SECTION`, `TIME_WINDOW_SECTION`,
/// `SERVICE_TIME_SECTION`, `RELEASE_TIME_SECTION`, `PRIZE_SECTION` and
/// `PICKUP_AND_DELIVERY_SECTION` (which turns the nodes into shipments).
/// `DEPOT_SECTION` may list several depots. Per vehicle:
/// `CAPACITY_SECTION`, `VEHICLES_DEPOT_SECTION`,
/// `VEHICLES_FIXED_COST_SECTION`, `VEHICLES_UNIT_DISTANCE_COST_SECTION`
/// and `VEHICLES_RELOAD_DEPOT_SECTION`. Specifications: `CAPACITY`,
/// `VEHICLES`, `SERVICE_TIME`, `DISTANCE`, `VEHICLES_MAX_DURATION`,
/// `VEHICLES_MAX_DISTANCE` and `VEHICLES_MAX_RELOADS`.
///
/// Without `VEHICLES` the fleet has one vehicle per job. Vehicles start
/// at the first depot unless a section says otherwise. A client with a
/// prize is optional. Travel time equals distance.
pub fn parse_vrplib(text: &str, rounding: Rounding) -> Result<Instance> {
    let mut specs: FxHashMap<String, String> = FxHashMap::default();
    let mut sections: FxHashMap<String, Vec<Vec<f64>>> = FxHashMap::default();
    let mut current: Option<String> = None;
    for line in text.lines().map(str::trim) {
        if line.is_empty() {
            continue;
        }
        if line == "EOF" {
            break;
        }
        if line.ends_with("_SECTION") {
            current = Some(line.to_owned());
            sections.entry(line.to_owned()).or_default();
            continue;
        }
        if let Some((key, value)) = line.split_once(':')
            && key
                .trim()
                .chars()
                .all(|c| c.is_ascii_uppercase() || c == '_')
        {
            specs.insert(key.trim().to_owned(), value.trim().to_owned());
            current = None;
            continue;
        }
        let Some(section) = &current else {
            bail!("unexpected line outside a section: {line}");
        };
        let row = numbers(line)?;
        sections.get_mut(section).expect("section exists").push(row);
    }
    let spec_number = |key: &str| -> Result<Option<f64>> {
        specs
            .get(key)
            .map(|value| {
                value
                    .parse::<f64>()
                    .with_context(|| format!("{key} is not a number"))
            })
            .transpose()
    };
    let size = spec_number("DIMENSION")?.context("missing DIMENSION")? as usize;
    ensure!(size >= 2, "DIMENSION must be at least 2");
    let table = |name: &str, columns: usize| -> Result<Option<Vec<Vec<f64>>>> {
        let Some(rows) = sections.get(name) else {
            return Ok(None);
        };
        ensure!(rows.len() == size, "{name} must have {size} rows");
        let mut result = vec![Vec::new(); size];
        for row in rows {
            ensure!(row.len() > columns, "{name}: short row");
            let index = row[0] as usize;
            ensure!(
                (1..=size).contains(&index),
                "{name}: node {index} out of range"
            );
            result[index - 1] = row[1..].to_vec();
        }
        Ok(Some(result))
    };

    let mut coordinates = Vec::new();
    let distances = if let Some(rows) = sections.get("EDGE_WEIGHT_SECTION") {
        let flat: Vec<f64> = rows.iter().flatten().copied().collect();
        let format = specs
            .get("EDGE_WEIGHT_FORMAT")
            .map_or("FULL_MATRIX", String::as_str);
        let mut values = vec![0.0; size * size];
        let mut next = flat.iter().copied();
        let mut take = || next.next().context("EDGE_WEIGHT_SECTION is too short");
        match format {
            "FULL_MATRIX" => {
                for slot in &mut values {
                    *slot = take()?;
                }
            }
            "LOWER_ROW" | "LOWER_DIAG_ROW" => {
                let diagonal = format == "LOWER_DIAG_ROW";
                for from in 0..size {
                    let end = if diagonal { from + 1 } else { from };
                    for to in 0..end {
                        let value = take()?;
                        values[from * size + to] = value;
                        values[to * size + from] = value;
                    }
                }
            }
            "UPPER_ROW" | "UPPER_DIAG_ROW" => {
                let diagonal = format == "UPPER_DIAG_ROW";
                for from in 0..size {
                    let start = if diagonal { from } else { from + 1 };
                    for to in start..size {
                        let value = take()?;
                        values[from * size + to] = value;
                        values[to * size + from] = value;
                    }
                }
            }
            other => bail!("unsupported EDGE_WEIGHT_FORMAT {other}"),
        }
        if let Some(rows) = table("NODE_COORD_SECTION", 2)? {
            coordinates = rows.iter().map(|row| (row[0], row[1])).collect();
        }
        values
    } else {
        let rows = table("NODE_COORD_SECTION", 2)?.context("missing NODE_COORD_SECTION")?;
        let kind = specs
            .get("EDGE_WEIGHT_TYPE")
            .map_or("EUC_2D", String::as_str);
        ensure!(
            kind == "EUC_2D" || kind == "EXACT_2D",
            "unsupported EDGE_WEIGHT_TYPE {kind}"
        );
        coordinates = rows.iter().map(|row| (row[0], row[1])).collect();
        euclidean(&coordinates, rounding)
    };

    let mut depots: Vec<usize> = sections
        .get("DEPOT_SECTION")
        .map(|rows| {
            rows.iter()
                .flatten()
                .filter(|value| **value >= 1.0)
                .map(|value| *value as usize - 1)
                .collect()
        })
        .unwrap_or_default();
    if depots.is_empty() {
        depots.push(0);
    }
    ensure!(
        depots.iter().all(|depot| *depot < size),
        "depot out of range"
    );
    let tables = Tables {
        demands: table("DEMAND_SECTION", 1)?,
        backhauls: table("BACKHAUL_SECTION", 1)?,
        windows: table("TIME_WINDOW_SECTION", 2)?,
        services: table("SERVICE_TIME_SECTION", 1)?,
        releases: table("RELEASE_TIME_SECTION", 1)?,
        prizes: table("PRIZE_SECTION", 1)?,
        pairs: table("PICKUP_AND_DELIVERY_SECTION", 6)?,
        service_all: spec_number("SERVICE_TIME")?.unwrap_or(0.0),
    };
    let (clients, shipments) = jobs(&tables, &depots, size)?;

    let jobs = clients.len() + shipments.len();
    let fleet = match spec_number("VEHICLES")? {
        Some(count) => count as usize,
        None => jobs,
    };
    let per_vehicle = |name: &str| -> Result<Option<Vec<Vec<f64>>>> {
        let Some(rows) = sections.get(name) else {
            return Ok(None);
        };
        ensure!(rows.len() == fleet, "{name} must have {fleet} rows");
        let mut result = vec![Vec::new(); fleet];
        for row in rows {
            ensure!(row.len() >= 2, "{name}: short row");
            let index = row[0] as usize;
            ensure!(
                (1..=fleet).contains(&index),
                "{name}: vehicle {index} out of range"
            );
            result[index - 1] = row[1..].to_vec();
        }
        Ok(Some(result))
    };
    let capacities = per_vehicle("CAPACITY_SECTION")?;
    let homes = per_vehicle("VEHICLES_DEPOT_SECTION")?;
    let fixed = per_vehicle("VEHICLES_FIXED_COST_SECTION")?;
    let unit = per_vehicle("VEHICLES_UNIT_DISTANCE_COST_SECTION")?;
    let reloads = per_vehicle("VEHICLES_RELOAD_DEPOT_SECTION")?;
    let capacity = spec_number("CAPACITY")?;
    let max_duration = match spec_number("VEHICLES_MAX_DURATION")? {
        Some(value) => Some(value),
        None => spec_number("DISTANCE")?,
    };
    let max_distance = spec_number("VEHICLES_MAX_DISTANCE")?;
    let max_reloads = spec_number("VEHICLES_MAX_RELOADS")?.map(|value| value as usize);
    let depot_number = |value: f64, what: &str| -> Result<usize> {
        depots
            .iter()
            .position(|node| *node + 1 == value as usize)
            .with_context(|| format!("{what}: {value} is not a depot"))
    };
    // Vehicles with the same attributes form one type.
    let mut vehicle_types: Vec<VehicleType> = Vec::new();
    for vehicle in 0..fleet {
        let home = match &homes {
            Some(rows) => depot_number(rows[vehicle][0], "VEHICLES_DEPOT_SECTION")?,
            None => 0,
        };
        let reload_depots = match &reloads {
            Some(rows) => rows[vehicle]
                .iter()
                .map(|value| depot_number(*value, "VEHICLES_RELOAD_DEPOT_SECTION"))
                .collect::<Result<Vec<usize>>>()?,
            None => Vec::new(),
        };
        let candidate = VehicleType {
            count: 1,
            capacity: match &capacities {
                Some(rows) => rows[vehicle].clone(),
                None => capacity.map(|value| vec![value]).unwrap_or_default(),
            },
            start_depot: Some(home),
            end_depot: Some(home),
            fixed_cost: fixed.as_ref().map_or(0.0, |rows| rows[vehicle][0]),
            unit_distance_cost: unit.as_ref().map_or(1.0, |rows| rows[vehicle][0]),
            shift_duration: max_duration,
            max_distance,
            max_reloads,
            reload_depots,
            ..VehicleType::default()
        };
        let same = vehicle_types.iter_mut().find(|other| {
            other.capacity == candidate.capacity
                && other.start_depot == candidate.start_depot
                && other.fixed_cost == candidate.fixed_cost
                && other.unit_distance_cost == candidate.unit_distance_cost
                && other.reload_depots == candidate.reload_depots
        });
        match same {
            Some(other) => other.count += 1,
            None => vehicle_types.push(candidate),
        }
    }
    let depot_window = |node: usize| -> Option<TimeWindow> {
        let row = match (&tables.windows, &tables.pairs) {
            (Some(rows), _) => &rows[node][..2],
            (None, Some(rows)) => &rows[node][1..3],
            (None, None) => return None,
        };
        Some(TimeWindow::new(row[0], row[1]))
    };
    let matrix = Matrix::new(size, distances);
    let problem = VrpProblem {
        profiles: vec![Profile {
            name: "instance".to_owned(),
            distances: matrix.clone(),
            durations: matrix,
            time_slices: Vec::new(),
        }],
        depots: depots
            .iter()
            .map(|node| Depot {
                name: format!("{}", node + 1),
                location: *node,
                time_window: depot_window(*node),
                service_duration: 0.0,
            })
            .collect(),
        vehicle_types,
        clients,
        shipments,
        ..VrpProblem::default()
    };
    Ok(Instance {
        name: specs.get("NAME").cloned().unwrap_or_default(),
        problem,
        coordinates,
    })
}

/// Node tables of an instance, indexed by node.
struct Tables {
    demands: Option<Vec<Vec<f64>>>,
    backhauls: Option<Vec<Vec<f64>>>,
    windows: Option<Vec<Vec<f64>>>,
    services: Option<Vec<Vec<f64>>>,
    releases: Option<Vec<Vec<f64>>>,
    prizes: Option<Vec<Vec<f64>>>,
    /// Demand, window, service time, pickup node and delivery node.
    pairs: Option<Vec<Vec<f64>>>,
    service_all: f64,
}

/// Clients, or shipments when the instance pairs pickups with
/// deliveries.
fn jobs(tables: &Tables, depots: &[usize], size: usize) -> Result<(Vec<Client>, Vec<Shipment>)> {
    if let Some(rows) = &tables.pairs {
        let stop = |node: usize| ShipmentStop {
            location: node,
            service_duration: rows[node][3],
            time_windows: vec![TimeWindow::new(rows[node][1], rows[node][2])],
            ..ShipmentStop::default()
        };
        let mut shipments = Vec::new();
        for (node, row) in rows.iter().enumerate() {
            let (from, to) = (row[4], row[5]);
            if depots.contains(&node) || from != 0.0 || to < 1.0 {
                continue;
            }
            let mate = to as usize - 1;
            ensure!(
                mate < size && !depots.contains(&mate),
                "PICKUP_AND_DELIVERY_SECTION: bad delivery node {to}"
            );
            shipments.push(Shipment {
                name: format!("{} -> {}", node + 1, mate + 1),
                pickup: stop(node),
                delivery: stop(mate),
                amount: vec![row[0]],
                ..Shipment::default()
            });
        }
        return Ok((Vec::new(), shipments));
    }
    let column =
        |rows: &Option<Vec<Vec<f64>>>, node: usize| rows.as_ref().map(|rows| rows[node][0]);
    let mut clients = Vec::with_capacity(size - depots.len());
    for node in 0..size {
        if depots.contains(&node) {
            continue;
        }
        // A prize makes a client optional, as in the benchmark sets.
        let prize = column(&tables.prizes, node).unwrap_or(0.0);
        clients.push(Client {
            name: format!("{}", node + 1),
            location: node,
            delivery: tables
                .demands
                .as_ref()
                .map(|rows| rows[node].clone())
                .unwrap_or_default(),
            pickup: tables
                .backhauls
                .as_ref()
                .map(|rows| rows[node].clone())
                .unwrap_or_default(),
            service_duration: column(&tables.services, node).unwrap_or(tables.service_all),
            time_windows: tables
                .windows
                .as_ref()
                .map(|rows| vec![TimeWindow::new(rows[node][0], rows[node][1])])
                .unwrap_or_default(),
            release_time: column(&tables.releases, node).unwrap_or(0.0),
            prize,
            required: prize == 0.0,
            ..Client::default()
        });
    }
    Ok((clients, Vec::new()))
}

/// Parses a CVRPLIB solution file: `Route #k: a b c` lines with client
/// numbers counted from 1 (the depot is not numbered), and a `Cost`
/// line. Returns the routes as zero-based client indices and the cost.
pub fn parse_vrplib_solution(text: &str) -> Result<(Vec<Vec<usize>>, Option<f64>)> {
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
                    .with_context(|| format!("bad client number '{token}'"))?;
                ensure!(number >= 1, "client numbers start at 1");
                route.push(number - 1);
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
    Ok((routes, cost))
}

/// How [`write_vrplib`] states the travel costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VrplibWeights {
    /// `EUC_2D` coordinates when the instance has them and its distances
    /// are their Euclidean distances under one of the rounding
    /// conventions; an explicit matrix otherwise.
    #[default]
    Auto,
    /// Always an explicit `FULL_MATRIX` of the distances.
    Explicit,
    /// An explicit matrix of the durations, for readers that minimize
    /// travel time.
    Durations,
}

/// An instance as VRPLIB text, with what the format could not carry.
#[derive(Debug, Clone, PartialEq)]
pub struct VrplibText {
    pub text: String,
    /// Parts of the problem the file does not state.
    pub dropped: Vec<String>,
}

fn row(values: impl IntoIterator<Item = f64>) -> String {
    values
        .into_iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Writes an instance in the VRPLIB dialect [`parse_vrplib`] reads.
///
/// Nodes are numbered depots first, then clients, or (for a problem of
/// shipments only) the pickup and the delivery of each shipment. Several
/// clients at one matrix location become several nodes. The format has
/// one weight per node pair, one time window per node and no skills,
/// breaks, groups or shifts; such parts are listed in `dropped`.
pub fn write_vrplib(instance: &Instance, weights: VrplibWeights) -> Result<VrplibText> {
    let p = &instance.problem;
    ensure!(!p.profiles.is_empty(), "the problem has no profile");
    ensure!(!p.depots.is_empty(), "the problem has no depot");
    let mut dropped = Vec::new();
    let pairs = !p.shipments.is_empty();
    if pairs && !p.clients.is_empty() {
        dropped.push("clients (a file holds clients or shipments, not both)".to_owned());
    }
    // Node -> matrix location.
    let mut locations: Vec<usize> = p.depots.iter().map(|depot| depot.location).collect();
    let depots = locations.len();
    if pairs {
        for shipment in &p.shipments {
            locations.push(shipment.pickup.location);
            locations.push(shipment.delivery.location);
        }
    } else {
        locations.extend(p.clients.iter().map(|client| client.location));
    }
    let size = locations.len();
    let profile = &p.profiles[0];
    if p.profiles.len() > 1 {
        dropped.push("profiles after the first".to_owned());
    }
    let matrix = match weights {
        VrplibWeights::Durations => &profile.durations,
        _ => &profile.distances,
    };
    if profile.durations != profile.distances {
        dropped.push(match weights {
            VrplibWeights::Durations => "distances (durations are the weights)".to_owned(),
            _ => "durations (distances are the weights)".to_owned(),
        });
    }
    if !profile.time_slices.is_empty() {
        dropped.push("time-dependent travel".to_owned());
    }
    let has_coordinates = !instance.coordinates.is_empty();
    let node_coordinates: Vec<(f64, f64)> = if has_coordinates {
        locations
            .iter()
            .map(|location| instance.coordinates[*location])
            .collect()
    } else {
        Vec::new()
    };
    let weight = |from: usize, to: usize| {
        let value = matrix.get(locations[from], locations[to]);
        if value.is_finite() && value >= 0.0 {
            value
        } else {
            // No way through: larger than any route.
            1e9
        }
    };
    let euclidean_as = (weights == VrplibWeights::Auto && has_coordinates)
        .then(|| {
            [
                Rounding::Exact,
                Rounding::Nearest,
                Rounding::TruncateOneDecimal,
                Rounding::ThreeDecimals,
            ]
            .into_iter()
            .find(|rounding| {
                let values = euclidean(&node_coordinates, *rounding);
                (0..size).all(|from| {
                    (0..size).all(|to| (values[from * size + to] - weight(from, to)).abs() < 1e-9)
                })
            })
        })
        .flatten();

    let mut text = String::new();
    let name = if instance.name.is_empty() {
        "netweevil"
    } else {
        &instance.name
    };
    text.push_str(&format!("NAME : {name}\n"));
    match euclidean_as {
        Some(rounding) => text.push_str(&format!(
            "COMMENT : written by netweevil; distances are Euclidean, {}\n",
            match rounding {
                Rounding::Exact => "not rounded",
                Rounding::Nearest => "rounded to the nearest integer",
                Rounding::TruncateOneDecimal => "truncated to one decimal",
                Rounding::ThreeDecimals => "rounded to three decimals",
            }
        )),
        None => text.push_str("COMMENT : written by netweevil\n"),
    }
    let uniform = |value: &dyn Fn(&crate::model::VehicleType) -> Vec<f64>| {
        let first = value(&p.vehicle_types[0]);
        p.vehicle_types
            .iter()
            .all(|vehicle| value(vehicle) == first)
            .then_some(first)
    };
    ensure!(!p.vehicle_types.is_empty(), "the problem has no vehicles");
    let fleet: usize = p.vehicle_types.iter().map(|vehicle| vehicle.count).sum();
    text.push_str(if pairs {
        "TYPE : PDPTW\n"
    } else {
        "TYPE : CVRP\n"
    });
    text.push_str(&format!("DIMENSION : {size}\n"));
    text.push_str(&format!("VEHICLES : {fleet}\n"));
    let capacity = uniform(&|vehicle| vehicle.capacity.clone());
    if let Some(capacity) = &capacity
        && capacity.len() == 1
    {
        text.push_str(&format!("CAPACITY : {}\n", capacity[0]));
    }
    if let Some(value) = uniform(&|vehicle| vehicle.shift_duration.into_iter().collect())
        && let Some(value) = value.first()
    {
        text.push_str(&format!("VEHICLES_MAX_DURATION : {value}\n"));
    } else if p
        .vehicle_types
        .iter()
        .any(|vehicle| vehicle.shift_duration.is_some())
    {
        dropped.push("shift durations that differ between vehicle types".to_owned());
    }
    if let Some(value) = uniform(&|vehicle| vehicle.max_distance.into_iter().collect())
        && let Some(value) = value.first()
    {
        text.push_str(&format!("VEHICLES_MAX_DISTANCE : {value}\n"));
    } else if p
        .vehicle_types
        .iter()
        .any(|vehicle| vehicle.max_distance.is_some())
    {
        dropped.push("distance limits that differ between vehicle types".to_owned());
    }
    if let Some(value) = uniform(&|vehicle| {
        vehicle
            .max_reloads
            .map(|count| count as f64)
            .into_iter()
            .collect()
    }) && let Some(value) = value.first()
    {
        text.push_str(&format!("VEHICLES_MAX_RELOADS : {value}\n"));
    }
    for vehicle in &p.vehicle_types {
        for (what, used) in [
            ("skills", !vehicle.skills.is_empty()),
            ("breaks", !vehicle.breaks.is_empty()),
            (
                "shifts",
                vehicle.shift.is_some() || vehicle.latest_start.is_some(),
            ),
            ("overtime", vehicle.max_overtime > 0.0),
            ("duration costs", vehicle.unit_duration_cost != 0.0),
            ("stop limits", vehicle.max_stops.is_some()),
            (
                "initial loads",
                vehicle.initial_load.iter().any(|load| *load != 0.0),
            ),
            (
                "open routes and separate end depots",
                vehicle.start_depot.is_none() || vehicle.end_depot != vehicle.start_depot,
            ),
        ] {
            let what = what.to_owned();
            if used && !dropped.contains(&what) {
                dropped.push(what);
            }
        }
    }
    if !p.groups.is_empty() {
        dropped.push("client groups".to_owned());
    }
    if p.objective.makespan_cost != 0.0 {
        dropped.push("the makespan term".to_owned());
    }
    match euclidean_as {
        Some(_) => text.push_str("EDGE_WEIGHT_TYPE : EUC_2D\n"),
        None => {
            text.push_str("EDGE_WEIGHT_TYPE : EXPLICIT\nEDGE_WEIGHT_FORMAT : FULL_MATRIX\n");
        }
    }
    if has_coordinates {
        text.push_str("NODE_COORD_SECTION\n");
        for (node, (x, y)) in node_coordinates.iter().enumerate() {
            text.push_str(&format!("{} {x} {y}\n", node + 1));
        }
    }
    if euclidean_as.is_none() {
        text.push_str("EDGE_WEIGHT_SECTION\n");
        for from in 0..size {
            text.push_str(&row((0..size).map(|to| weight(from, to))));
            text.push('\n');
        }
    }
    let depot_window = |depot: &crate::model::Depot| {
        let window = depot.time_window.unwrap_or_default();
        (window.earliest, window.latest)
    };
    let horizon = p
        .depots
        .iter()
        .filter_map(|depot| depot_window(depot).1)
        .fold(0.0f64, f64::max);
    let single_window = |windows: &[TimeWindow], what: &str, dropped: &mut Vec<String>| {
        if windows.len() > 1 {
            let note = format!("all but the first time window of {what}");
            if !dropped.contains(&note) {
                dropped.push(note);
            }
        }
        windows.first().copied().unwrap_or_default()
    };
    // Largest finite time of the file: the stand-in for "no deadline".
    let open_end = {
        let mut latest = horizon;
        for client in &p.clients {
            for window in &client.time_windows {
                latest = latest
                    .max(window.latest.unwrap_or(0.0))
                    .max(window.earliest);
            }
        }
        if latest > 0.0 {
            latest.max(horizon)
        } else {
            1e9
        }
    };
    let section = |text: &mut String, name: &str, rows: Vec<String>| {
        text.push_str(name);
        text.push('\n');
        for (node, values) in rows.iter().enumerate() {
            text.push_str(&format!("{} {values}\n", node + 1));
        }
    };
    if pairs {
        let mut rows = Vec::with_capacity(size);
        for depot in &p.depots {
            let (early, late) = depot_window(depot);
            rows.push(row([0.0, early, late.unwrap_or(1e9), 0.0, 0.0, 0.0]));
        }
        for (index, shipment) in p.shipments.iter().enumerate() {
            if shipment.amount.len() > 1 {
                dropped.push("load dimensions after the first".to_owned());
            }
            if !shipment.required || shipment.prize != 0.0 {
                dropped.push("optional shipments and prizes".to_owned());
            }
            let amount = shipment.amount.first().copied().unwrap_or(0.0);
            let (pickup, delivery) = (depots + 2 * index + 1, depots + 2 * index + 2);
            for (stop, demand, from, to) in [
                (&shipment.pickup, amount, 0, delivery),
                (&shipment.delivery, -amount, pickup, 0),
            ] {
                let window = single_window(&stop.time_windows, "a shipment stop", &mut dropped);
                rows.push(row([
                    demand,
                    window.earliest,
                    window.latest.unwrap_or(1e9),
                    stop.service_duration,
                    from as f64,
                    to as f64,
                ]));
            }
        }
        dropped.dedup();
        section(&mut text, "PICKUP_AND_DELIVERY_SECTION", rows);
    } else {
        let dims = p
            .clients
            .iter()
            .map(|client| client.delivery.len())
            .max()
            .unwrap_or(0)
            .max(1);
        let padded = |values: &[f64], width: usize| {
            let mut values = values.to_vec();
            values.resize(width, 0.0);
            values
        };
        let mut rows: Vec<String> = (0..depots).map(|_| row(vec![0.0; dims])).collect();
        rows.extend(
            p.clients
                .iter()
                .map(|client| row(padded(&client.delivery, dims))),
        );
        section(&mut text, "DEMAND_SECTION", rows);
        if p.clients
            .iter()
            .any(|client| client.pickup.iter().any(|amount| *amount != 0.0))
        {
            let dims = p
                .clients
                .iter()
                .map(|client| client.pickup.len())
                .max()
                .unwrap_or(1);
            let mut rows: Vec<String> = (0..depots).map(|_| row(vec![0.0; dims])).collect();
            rows.extend(
                p.clients
                    .iter()
                    .map(|client| row(padded(&client.pickup, dims))),
            );
            section(&mut text, "BACKHAUL_SECTION", rows);
        }
        let timed = p.depots.iter().any(|depot| depot.time_window.is_some())
            || p.clients
                .iter()
                .any(|client| !client.time_windows.is_empty());
        if timed {
            let mut rows = Vec::with_capacity(size);
            for depot in &p.depots {
                let (early, late) = depot_window(depot);
                rows.push(row([early, late.unwrap_or(open_end)]));
            }
            for client in &p.clients {
                let window = if client.time_windows.is_empty() {
                    TimeWindow {
                        earliest: 0.0,
                        latest: Some(open_end),
                    }
                } else {
                    single_window(&client.time_windows, "a client", &mut dropped)
                };
                rows.push(row([window.earliest, window.latest.unwrap_or(open_end)]));
            }
            section(&mut text, "TIME_WINDOW_SECTION", rows);
        }
        let column = |text: &mut String, name: &str, value: &dyn Fn(&Client) -> f64| {
            if p.clients.iter().any(|client| value(client) != 0.0) {
                let mut rows: Vec<String> = (0..depots).map(|_| "0".to_owned()).collect();
                rows.extend(p.clients.iter().map(|client| value(client).to_string()));
                section(text, name, rows);
            }
        };
        column(&mut text, "SERVICE_TIME_SECTION", &|client| {
            client.service_duration
        });
        column(&mut text, "RELEASE_TIME_SECTION", &|client| {
            client.release_time
        });
        column(&mut text, "PRIZE_SECTION", &|client| {
            if client.required { 0.0 } else { client.prize }
        });
        for client in &p.clients {
            for (what, used) in [
                ("skills", !client.skills.is_empty()),
                (
                    "vehicle type restrictions",
                    client.allowed_vehicle_types.is_some(),
                ),
                ("soft deadlines", client.soft_latest.is_some()),
                (
                    "optional clients without a prize",
                    !client.required && client.prize == 0.0,
                ),
            ] {
                let what = what.to_owned();
                if used && !dropped.contains(&what) {
                    dropped.push(what);
                }
            }
        }
    }
    if p.depots.iter().any(|depot| depot.service_duration != 0.0) {
        dropped.push("depot service durations".to_owned());
    }
    // Per-vehicle sections, one row per vehicle.
    let per_vehicle =
        |text: &mut String, name: &str, value: &dyn Fn(&crate::model::VehicleType) -> String| {
            text.push_str(name);
            text.push('\n');
            let mut number = 1;
            for vehicle in &p.vehicle_types {
                for _ in 0..vehicle.count {
                    text.push_str(&format!("{number} {}\n", value(vehicle)));
                    number += 1;
                }
            }
        };
    if capacity.as_ref().is_none_or(|capacity| capacity.len() != 1)
        && p.vehicle_types
            .iter()
            .any(|vehicle| !vehicle.capacity.is_empty())
    {
        per_vehicle(&mut text, "CAPACITY_SECTION", &|vehicle| {
            row(vehicle.capacity.clone())
        });
    }
    let home = |vehicle: &crate::model::VehicleType| vehicle.start_depot.unwrap_or(0) + 1;
    if p.vehicle_types.iter().any(|vehicle| home(vehicle) != 1) {
        per_vehicle(&mut text, "VEHICLES_DEPOT_SECTION", &|vehicle| {
            home(vehicle).to_string()
        });
    }
    if p.vehicle_types
        .iter()
        .any(|vehicle| vehicle.fixed_cost != 0.0)
    {
        per_vehicle(&mut text, "VEHICLES_FIXED_COST_SECTION", &|vehicle| {
            vehicle.fixed_cost.to_string()
        });
    }
    if p.vehicle_types
        .iter()
        .any(|vehicle| vehicle.unit_distance_cost != 1.0)
    {
        per_vehicle(
            &mut text,
            "VEHICLES_UNIT_DISTANCE_COST_SECTION",
            &|vehicle| vehicle.unit_distance_cost.to_string(),
        );
    }
    if p.vehicle_types
        .iter()
        .any(|vehicle| !vehicle.reload_depots.is_empty())
    {
        if p.vehicle_types
            .iter()
            .any(|vehicle| vehicle.reload_depots.is_empty())
        {
            dropped.push("vehicles without reload depots reload at their own depot".to_owned());
        }
        per_vehicle(&mut text, "VEHICLES_RELOAD_DEPOT_SECTION", &|vehicle| {
            if vehicle.reload_depots.is_empty() {
                home(vehicle).to_string()
            } else {
                row(vehicle
                    .reload_depots
                    .iter()
                    .map(|depot| (*depot + 1) as f64))
            }
        });
    }
    text.push_str("DEPOT_SECTION\n");
    for depot in 0..depots {
        text.push_str(&format!("{}\n", depot + 1));
    }
    text.push_str("-1\nEOF\n");
    Ok(VrplibText { text, dropped })
}
