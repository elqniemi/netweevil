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
