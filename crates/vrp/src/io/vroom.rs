//! VROOM JSON: the problem format of VROOM and of the OpenRouteService
//! optimization endpoint, and VROOM's solution format.
//!
//! [`VroomInput`] is the problem as written. [`VroomInput::instance`]
//! turns it into a solver problem; it takes travel times and distances
//! from the input's own `matrices` when they are there, and otherwise
//! asks the caller for the matrix of a profile over the input's
//! coordinates. [`plan_to_vroom`] writes a plan in VROOM's solution
//! shape, and [`read_vroom_solution`] reads the routes of one back.
//!
//! What maps and what does not:
//!
//! - A VROOM vehicle becomes a vehicle type of one vehicle. Its cost is
//!   `fixed + per_hour * travel hours + per_km * km`, VROOM's defaults
//!   included, so the objective is travel time in seconds unless the
//!   input says otherwise. `matrices.<profile>.costs` is used as the leg
//!   cost when present.
//! - `speed_factor` divides the durations. `max_tasks` is a stop limit.
//!   A break takes its first time window and its `service`.
//! - `setup` is added to the service time of every job: it is not
//!   shared by consecutive stops at one location.
//! - `priority`: when any job has one, jobs are optional and the search
//!   trades a job for a prize that grows with its priority. Without
//!   priorities every job is required and is reported unassigned only
//!   when no route within the limits serves it.
//! - `max_travel_time`, per-skill or per-vehicle-type job durations,
//!   `steps`, `time_window` restrictions on breaks by load
//!   (`max_load`) and `max_distance` under a time objective are not
//!   applied; each is named in the instance's warnings.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::io::plan::{Plan, StopType};
use crate::model::{
    Break, Client, Depot, InitialRoute, Matrix, Profile, Shipment, ShipmentStop, Stop, TimeWindow,
    VehicleType, VrpProblem,
};

fn default_profile() -> String {
    "car".to_owned()
}

fn one() -> f64 {
    1.0
}

fn per_hour() -> f64 {
    3600.0
}

/// A VROOM problem. Unknown members are kept out rather than refused:
/// VROOM itself ignores them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VroomInput {
    #[serde(default)]
    pub jobs: Vec<VroomJob>,
    #[serde(default)]
    pub shipments: Vec<VroomShipment>,
    pub vehicles: Vec<VroomVehicle>,
    /// Custom matrices per profile.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub matrices: BTreeMap<String, VroomMatrices>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VroomMatrices {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durations: Option<Vec<Vec<f64>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distances: Option<Vec<Vec<f64>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub costs: Option<Vec<Vec<f64>>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VroomJob {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `[lon, lat]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location_index: Option<usize>,
    #[serde(default)]
    pub setup: f64,
    #[serde(default)]
    pub service: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivery: Vec<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pickup: Vec<f64>,
    /// Older inputs give one `amount` instead of `delivery`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub amount: Vec<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<u64>,
    #[serde(default)]
    pub priority: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub time_windows: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VroomShipmentStep {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location_index: Option<usize>,
    #[serde(default)]
    pub setup: f64,
    #[serde(default)]
    pub service: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub time_windows: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VroomShipment {
    pub pickup: VroomShipmentStep,
    pub delivery: VroomShipmentStep,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub amount: Vec<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<u64>,
    #[serde(default)]
    pub priority: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VroomCosts {
    #[serde(default)]
    pub fixed: f64,
    #[serde(default = "per_hour")]
    pub per_hour: f64,
    #[serde(default)]
    pub per_km: f64,
}

impl Default for VroomCosts {
    fn default() -> Self {
        Self {
            fixed: 0.0,
            per_hour: 3600.0,
            per_km: 0.0,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VroomBreak {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub time_windows: Vec<[f64; 2]>,
    #[serde(default)]
    pub service: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_load: Option<Vec<f64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VroomVehicle {
    pub id: u64,
    #[serde(default = "default_profile")]
    pub profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capacity: Vec<f64>,
    #[serde(default)]
    pub costs: VroomCosts,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_window: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub breaks: Vec<VroomBreak>,
    #[serde(default = "one")]
    pub speed_factor: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tasks: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_travel_time: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_distance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Value>,
}

/// Travel times and distances of one routing profile over the input's
/// locations, row-major.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VroomLegs {
    pub durations: Vec<f64>,
    pub distances: Vec<f64>,
}

/// A VROOM problem as a solver problem.
#[derive(Debug, Clone)]
pub struct VroomInstance {
    pub problem: VrpProblem,
    /// `(lon, lat)` per matrix location; empty when the input names
    /// locations by index only.
    pub coordinates: Vec<(f64, f64)>,
    /// Real distances per solver profile, row-major, for
    /// [`crate::io::ProfileLegs`]: the solver's own distance matrix holds
    /// the leg cost.
    pub distances: Vec<Vec<f64>>,
    /// Routing profile of each solver profile.
    pub routing_profiles: Vec<String>,
    /// Vehicle id per vehicle type, as the one id of its one vehicle.
    pub vehicle_ids: Vec<Vec<String>>,
    /// Input members that were not applied.
    pub warnings: Vec<String>,
}

/// Parses VROOM problem JSON.
pub fn parse_vroom(text: &str) -> Result<VroomInput> {
    serde_json::from_str(text).context("parsing VROOM JSON")
}

/// Whether JSON text looks like a VROOM problem rather than a NetWeevil
/// request: it has `vehicles` whose entries carry a numeric `id`, and
/// no `fleet`.
pub fn looks_like_vroom(value: &Value) -> bool {
    value.get("fleet").is_none()
        && value.get("request").is_none()
        && value
            .get("vehicles")
            .and_then(Value::as_array)
            .is_some_and(|vehicles| {
                vehicles
                    .iter()
                    .all(|vehicle| vehicle.get("id").is_some_and(Value::is_u64))
            })
        && (value.get("jobs").is_some() || value.get("shipments").is_some())
}

#[derive(Default)]
struct Locations {
    coordinates: Vec<(f64, f64)>,
    seen: BTreeMap<(u64, u64), usize>,
    indexed: bool,
    largest_index: usize,
}

impl Locations {
    fn resolve(
        &mut self,
        location: Option<[f64; 2]>,
        index: Option<usize>,
        what: &str,
    ) -> Result<usize> {
        if self.indexed {
            let index = index.with_context(|| {
                format!("{what}: with custom matrices every location needs a location_index")
            })?;
            self.largest_index = self.largest_index.max(index);
            if let Some([lon, lat]) = location {
                if self.coordinates.len() <= index {
                    self.coordinates.resize(index + 1, (f64::NAN, f64::NAN));
                }
                self.coordinates[index] = (lon, lat);
            }
            return Ok(index);
        }
        let [lon, lat] = location.with_context(|| format!("{what}: missing location"))?;
        ensure!(
            lon.is_finite() && lat.is_finite(),
            "{what}: location is not finite"
        );
        let next = self.coordinates.len();
        let index = *self
            .seen
            .entry((lon.to_bits(), lat.to_bits()))
            .or_insert(next);
        if index == next {
            self.coordinates.push((lon, lat));
        }
        Ok(index)
    }
}

fn windows(list: &[[f64; 2]]) -> Vec<TimeWindow> {
    list.iter()
        .map(|[earliest, latest]| TimeWindow::new(*earliest, *latest))
        .collect()
}

fn flatten(matrix: &[Vec<f64>], size: usize, what: &str) -> Result<Vec<f64>> {
    ensure!(
        matrix.len() >= size && matrix.iter().all(|row| row.len() == matrix.len()),
        "{what} must be a square matrix of at least {size} rows"
    );
    let mut values = Vec::with_capacity(size * size);
    for row in &matrix[..size] {
        values.extend_from_slice(&row[..size]);
    }
    Ok(values)
}

impl VroomInput {
    /// Converts the input. `route` is asked once per routing profile
    /// that has no custom matrix, with the profile name and the
    /// `(lon, lat)` positions, and returns travel times in seconds and
    /// distances in metres between all of them.
    pub fn instance(
        &self,
        route: &mut dyn FnMut(&str, &[(f64, f64)]) -> Result<VroomLegs>,
    ) -> Result<VroomInstance> {
        ensure!(!self.vehicles.is_empty(), "the problem has no vehicles");
        let mut warnings: Vec<String> = Vec::new();
        let mut warn = |text: &str| {
            if !warnings.iter().any(|known| known == text) {
                warnings.push(text.to_owned());
            }
        };
        let mut locations = Locations {
            indexed: !self.matrices.is_empty(),
            ..Locations::default()
        };
        if locations.indexed {
            for vehicle in &self.vehicles {
                ensure!(
                    self.matrices.contains_key(&vehicle.profile),
                    "vehicle {}: no matrix for profile '{}'",
                    vehicle.id,
                    vehicle.profile
                );
            }
        }

        // Depots: one per distinct start or end location.
        let mut depots: Vec<Depot> = Vec::new();
        let depot_at = |location: usize, depots: &mut Vec<Depot>| match depots
            .iter()
            .position(|depot| depot.location == location)
        {
            Some(index) => index,
            None => {
                depots.push(Depot {
                    name: format!("depot-{}", depots.len() + 1),
                    location,
                    ..Depot::default()
                });
                depots.len() - 1
            }
        };
        let mut ends = Vec::with_capacity(self.vehicles.len());
        for vehicle in &self.vehicles {
            let what = format!("vehicle {}", vehicle.id);
            let start = match (vehicle.start, vehicle.start_index) {
                (None, None) => None,
                (location, index) => Some(locations.resolve(location, index, &what)?),
            };
            let end = match (vehicle.end, vehicle.end_index) {
                (None, None) => None,
                (location, index) => Some(locations.resolve(location, index, &what)?),
            };
            ensure!(
                start.is_some() || end.is_some(),
                "{what}: a start or an end is needed"
            );
            ends.push((
                start.map(|location| depot_at(location, &mut depots)),
                end.map(|location| depot_at(location, &mut depots)),
            ));
        }

        let prioritized = self.jobs.iter().any(|job| job.priority > 0)
            || self.shipments.iter().any(|shipment| shipment.priority > 0);
        let skills = |list: &[u64]| list.iter().map(u64::to_string).collect::<Vec<_>>();
        let mut clients = Vec::with_capacity(self.jobs.len());
        for job in &self.jobs {
            let what = format!("job {}", job.id);
            if job.setup != 0.0 {
                warn("setup times are added to each job's service time");
            }
            clients.push(Client {
                name: job.id.to_string(),
                location: locations.resolve(job.location, job.location_index, &what)?,
                delivery: if job.delivery.is_empty() {
                    job.amount.clone()
                } else {
                    job.delivery.clone()
                },
                pickup: job.pickup.clone(),
                service_duration: job.setup + job.service,
                time_windows: windows(&job.time_windows),
                skills: skills(&job.skills),
                required: !prioritized,
                prize: f64::from(job.priority),
                ..Client::default()
            });
        }
        let mut shipments = Vec::with_capacity(self.shipments.len());
        for shipment in &self.shipments {
            let mut stop = |step: &VroomShipmentStep, kind: &str| -> Result<ShipmentStop> {
                let what = format!("shipment {kind} {}", step.id);
                Ok(ShipmentStop {
                    location: locations.resolve(step.location, step.location_index, &what)?,
                    service_duration: step.setup + step.service,
                    time_windows: windows(&step.time_windows),
                    ..ShipmentStop::default()
                })
            };
            shipments.push(Shipment {
                name: format!("{}-{}", shipment.pickup.id, shipment.delivery.id),
                pickup: stop(&shipment.pickup, "pickup")?,
                delivery: stop(&shipment.delivery, "delivery")?,
                amount: shipment.amount.clone(),
                skills: skills(&shipment.skills),
                required: !prioritized,
                prize: f64::from(shipment.priority),
                ..Shipment::default()
            });
        }
        let size = if locations.indexed {
            locations.largest_index + 1
        } else {
            locations.coordinates.len()
        };
        let coordinates = if locations.indexed
            && (locations.coordinates.len() < size
                || locations.coordinates.iter().any(|(lon, _)| lon.is_nan()))
        {
            Vec::new()
        } else {
            locations.coordinates
        };

        // Routing profiles: travel times and distances.
        let mut routed: BTreeMap<String, VroomLegs> = BTreeMap::new();
        for vehicle in &self.vehicles {
            if routed.contains_key(&vehicle.profile) {
                continue;
            }
            let legs = match self.matrices.get(&vehicle.profile) {
                Some(matrices) => {
                    let what = format!("matrices.{}", vehicle.profile);
                    let durations = match (&matrices.durations, &matrices.costs) {
                        (Some(durations), _) => {
                            flatten(durations, size, &format!("{what}.durations"))?
                        }
                        (None, Some(costs)) => flatten(costs, size, &format!("{what}.costs"))?,
                        (None, None) => bail!("{what}: durations are needed"),
                    };
                    let distances = match &matrices.distances {
                        Some(distances) => flatten(distances, size, &format!("{what}.distances"))?,
                        None => vec![0.0; size * size],
                    };
                    VroomLegs {
                        durations,
                        distances,
                    }
                }
                None => {
                    let legs = route(&vehicle.profile, &coordinates)
                        .with_context(|| format!("profile '{}'", vehicle.profile))?;
                    ensure!(
                        legs.durations.len() == size * size && legs.distances.len() == size * size,
                        "profile '{}': the matrices do not have {size} x {size} cells",
                        vehicle.profile
                    );
                    legs
                }
            };
            routed.insert(vehicle.profile.clone(), legs);
        }

        // Solver profiles: one per routing profile, speed and cost rates.
        let mut profiles: Vec<Profile> = Vec::new();
        let mut distances: Vec<Vec<f64>> = Vec::new();
        let mut routing_profiles: Vec<String> = Vec::new();
        let mut keys: Vec<(String, u64, u64, u64)> = Vec::new();
        let mut vehicle_types = Vec::with_capacity(self.vehicles.len());
        let mut vehicle_ids = Vec::with_capacity(self.vehicles.len());
        let mut longest = 0.0f64;
        for (vehicle, (start, end)) in self.vehicles.iter().zip(&ends) {
            let what = format!("vehicle {}", vehicle.id);
            ensure!(
                vehicle.speed_factor.is_finite() && vehicle.speed_factor > 0.0,
                "{what}: speed_factor must be positive"
            );
            let key = (
                vehicle.profile.clone(),
                vehicle.speed_factor.to_bits(),
                vehicle.costs.per_hour.to_bits(),
                vehicle.costs.per_km.to_bits(),
            );
            let profile = match keys.iter().position(|known| *known == key) {
                Some(index) => index,
                None => {
                    let legs = &routed[&vehicle.profile];
                    let custom_costs = self
                        .matrices
                        .get(&vehicle.profile)
                        .and_then(|matrices| matrices.costs.as_ref());
                    let durations: Vec<f64> = legs
                        .durations
                        .iter()
                        .map(|value| value / vehicle.speed_factor)
                        .collect();
                    let costs: Vec<f64> = match custom_costs {
                        Some(costs) => flatten(costs, size, "costs")?,
                        None => durations
                            .iter()
                            .zip(&legs.distances)
                            .map(|(duration, distance)| {
                                vehicle.costs.per_hour / 3600.0 * duration
                                    + vehicle.costs.per_km / 1000.0 * distance
                            })
                            .collect(),
                    };
                    for value in &costs {
                        if value.is_finite() {
                            longest = longest.max(*value);
                        }
                    }
                    profiles.push(Profile {
                        name: vehicle.profile.clone(),
                        distances: Matrix::new(size, costs),
                        durations: Matrix::new(size, durations),
                        time_slices: Vec::new(),
                    });
                    distances.push(legs.distances.clone());
                    routing_profiles.push(vehicle.profile.clone());
                    keys.push(key);
                    keys.len() - 1
                }
            };
            if vehicle.max_travel_time.is_some() {
                warn("max_travel_time is not applied");
            }
            if vehicle.steps.is_some() {
                warn("vehicle steps are not applied");
            }
            // The solver limits what it prices; that is the distance only
            // when the cost is the distance in metres.
            let max_distance = match vehicle.max_distance {
                Some(limit) if vehicle.costs.per_hour == 0.0 && vehicle.costs.per_km > 0.0 => {
                    Some(limit * vehicle.costs.per_km / 1000.0)
                }
                Some(_) => {
                    warn("max_distance is applied only when costs.per_hour is 0");
                    None
                }
                None => None,
            };
            let mut breaks = Vec::with_capacity(vehicle.breaks.len());
            for item in &vehicle.breaks {
                if item.max_load.is_some() {
                    warn("break max_load is not applied");
                }
                if item.time_windows.len() > 1 {
                    warn("only the first time window of a break is used");
                }
                let window = item.time_windows.first().copied().unwrap_or([0.0, 1e12]);
                breaks.push(Break {
                    earliest: window[0],
                    latest: window[1],
                    duration: item.service,
                });
            }
            vehicle_types.push(VehicleType {
                name: vehicle.id.to_string(),
                count: 1,
                capacity: vehicle.capacity.clone(),
                start_depot: *start,
                end_depot: *end,
                fixed_cost: vehicle.costs.fixed,
                shift: vehicle
                    .time_window
                    .map(|[earliest, latest]| TimeWindow::new(earliest, latest)),
                max_distance,
                unit_distance_cost: 1.0,
                profile,
                skills: skills(&vehicle.skills),
                max_stops: vehicle.max_tasks,
                breaks,
                ..VehicleType::default()
            });
            vehicle_ids.push(vec![vehicle.id.to_string()]);
        }
        if prioritized {
            // A prize above any detour, scaled by the priority, so more
            // priority is served first and a job is dropped only when it
            // does not fit.
            let base = 4.0 * longest.max(1.0) + 1.0;
            for client in &mut clients {
                client.prize = base * (1.0 + client.prize);
            }
            for shipment in &mut shipments {
                shipment.prize = base * (1.0 + shipment.prize);
            }
        }
        drop(warn);
        Ok(VroomInstance {
            problem: VrpProblem {
                profiles,
                depots,
                vehicle_types,
                clients,
                shipments,
                ..VrpProblem::default()
            },
            coordinates,
            distances,
            routing_profiles,
            vehicle_ids,
            warnings,
        })
    }
}

/// Encodes a path as a polyline string with five decimals, the encoding
/// of VROOM's route `geometry`. Positions are `[lon, lat]`.
pub fn encode_polyline(path: &[[f64; 2]]) -> String {
    let mut text = String::new();
    let mut previous = (0i64, 0i64);
    for [lon, lat] in path {
        let current = ((lat * 1e5).round() as i64, (lon * 1e5).round() as i64);
        for delta in [current.0 - previous.0, current.1 - previous.1] {
            let mut value = if delta < 0 { !(delta << 1) } else { delta << 1 };
            while value >= 0x20 {
                text.push((((value & 0x1f) | 0x20) as u8 + 63) as char);
                value >>= 5;
            }
            text.push((value as u8 + 63) as char);
        }
        previous = current;
    }
    text
}

fn id_value(id: &str) -> Value {
    match id.parse::<u64>() {
        Ok(number) => json!(number),
        Err(_) => json!(id),
    }
}

fn rounded(value: f64) -> Value {
    json!(value.round() as i64)
}

fn amounts(values: &[f64]) -> Value {
    Value::Array(values.iter().map(|value| rounded(*value)).collect())
}

/// Writes a plan in VROOM's solution shape: `code`, `summary`,
/// `unassigned` and `routes` with `steps`. Times and distances are
/// rounded to whole seconds and metres as VROOM reports them. A job's
/// `id` is a number when its name is one. Shipment steps carry the ids
/// of the input's pickup and delivery when the shipment is named
/// `<pickup id>-<delivery id>`, as [`VroomInput::instance`] names them.
/// A reload has no VROOM step type and is written as a step of type
/// `reload`.
pub fn plan_to_vroom(plan: &Plan) -> Value {
    let mut routes = Vec::with_capacity(plan.routes.len());
    for route in &plan.routes {
        let mut steps = Vec::with_capacity(route.stops.len());
        for stop in &route.stops {
            let mut step = json!({
                "type": stop.kind.as_str(),
                "arrival": rounded(stop.arrival_s),
                "duration": rounded(stop.travel_time_s),
                "setup": 0,
                "service": rounded(stop.service_s),
                "waiting_time": rounded(stop.waiting_s),
                "load": amounts(&stop.load),
                "distance": rounded(stop.distance_m),
                "violations": [],
            });
            if let Some(location) = stop.location {
                step["location"] = json!(location);
            }
            if let Some(index) = stop.location_index {
                step["location_index"] = json!(index);
            }
            match stop.kind {
                StopType::Job => {
                    step["id"] = id_value(&stop.id);
                    step["job"] = id_value(&stop.id);
                }
                StopType::Pickup | StopType::Delivery => {
                    let part = stop.id.split_once('-').map(|(pickup, delivery)| {
                        if stop.kind == StopType::Pickup {
                            pickup
                        } else {
                            delivery
                        }
                    });
                    step["id"] = id_value(part.unwrap_or(&stop.id));
                    step["shipment"] = json!(stop.id);
                }
                StopType::Reload => step["id"] = id_value(&stop.id),
                StopType::Start | StopType::End | StopType::Break => {}
            }
            steps.push(step);
        }
        let mut entry = json!({
            "vehicle": id_value(&route.vehicle),
            "cost": rounded(route.cost),
            "delivery": amounts(&route.delivery),
            "pickup": amounts(&route.pickup),
            "setup": 0,
            "service": rounded(route.service_s),
            "duration": rounded(route.travel_time_s),
            "waiting_time": rounded(route.waiting_s),
            "priority": 0,
            "distance": rounded(route.distance_m),
            "steps": steps,
            "violations": [],
        });
        if let Some(geometry) = &route.geometry {
            entry["geometry"] = json!(encode_polyline(geometry));
        }
        if let Some(money) = route.money {
            entry["money"] = json!(money);
        }
        routes.push(entry);
    }
    let unassigned: Vec<Value> = plan
        .unassigned
        .iter()
        .map(|entry| {
            let mut value = json!({
                "id": id_value(entry.id.split_once('-').map_or(&entry.id, |(pickup, _)| {
                    if entry.kind == "shipment" { pickup } else { &entry.id }
                })),
                "type": if entry.kind == "shipment" { "pickup" } else { "job" },
                "description": entry.reason.as_str(),
            });
            if let Some(location) = entry.location {
                value["location"] = json!(location);
            }
            value
        })
        .collect();
    let mut summary = json!({
        "cost": rounded(plan.summary.cost),
        "routes": plan.routes.len(),
        "unassigned": plan.unassigned.len(),
        "delivery": amounts(&plan.summary.delivery),
        "pickup": amounts(&plan.summary.pickup),
        "setup": 0,
        "service": rounded(plan.summary.service_s),
        "duration": rounded(plan.summary.travel_time_s),
        "waiting_time": rounded(plan.summary.waiting_s),
        "priority": 0,
        "distance": rounded(plan.summary.distance_m),
        "violations": [],
        "computing_times": {
            "loading": 0,
            "solving": (plan.stats.elapsed_s * 1000.0).round() as i64,
            "routing": 0,
        },
    });
    if let Some(money) = plan.summary.money {
        summary["money"] = json!(money);
    }
    json!({
        "code": 0,
        "summary": summary,
        "unassigned": unassigned,
        "routes": routes,
    })
}

/// Reads the routes of a VROOM solution as stop orders for a problem
/// built by [`VroomInput::instance`]: job steps by job id, shipment
/// steps by pickup or delivery id.
pub fn read_vroom_solution(text: &str, problem: &VrpProblem) -> Result<Vec<InitialRoute>> {
    let value: Value = serde_json::from_str(text).context("parsing VROOM solution JSON")?;
    let routes = value
        .get("routes")
        .and_then(Value::as_array)
        .context("the solution has no routes")?;
    let text_of = |value: Option<&Value>| match value {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Number(number)) => Some(number.to_string()),
        _ => None,
    };
    let mut result = Vec::with_capacity(routes.len());
    for route in routes {
        let vehicle = text_of(route.get("vehicle")).context("route without a vehicle")?;
        let vehicle_type = problem
            .vehicle_types
            .iter()
            .position(|candidate| candidate.name == vehicle)
            .with_context(|| format!("unknown vehicle {vehicle}"))?;
        let mut stops = Vec::new();
        for step in route
            .get("steps")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let kind = step.get("type").and_then(Value::as_str).unwrap_or("");
            let id = text_of(step.get("id").or_else(|| step.get("job")));
            match kind {
                "job" => {
                    let id = id.context("job step without an id")?;
                    let index = (0..problem.clients.len())
                        .find(|index| crate::io::plan::client_id(problem, *index) == id)
                        .with_context(|| format!("unknown job {id}"))?;
                    stops.push(Stop::Client(index));
                }
                "pickup" | "delivery" => {
                    let id = id.context("shipment step without an id")?;
                    let index = problem
                        .shipments
                        .iter()
                        .position(|shipment| {
                            shipment
                                .name
                                .split_once('-')
                                .is_some_and(|(pickup, delivery)| {
                                    if kind == "pickup" {
                                        pickup == id
                                    } else {
                                        delivery == id
                                    }
                                })
                        })
                        .with_context(|| format!("unknown shipment step {id}"))?;
                    stops.push(if kind == "pickup" {
                        Stop::Pickup(index)
                    } else {
                        Stop::Delivery(index)
                    });
                }
                _ => {}
            }
        }
        result.push(InitialRoute {
            vehicle_type,
            stops,
        });
    }
    Ok(result)
}
