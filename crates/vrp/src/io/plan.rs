//! A solution joined with the names, positions and true leg values of
//! its problem: the shape that every export format is written from and
//! that NetWeevil returns as JSON.
//!
//! The solver knows matrix indices and one "distance" matrix that it
//! prices. A caller that puts something else into that matrix (travel
//! time, money, a weighted sum) hands the real distances and the money
//! per leg to [`build_plan`] through [`PlanContext`], so a plan always
//! reports distance as distance.

use serde::{Deserialize, Serialize};

use crate::model::VrpProblem;
use crate::solution::{Activity, JobRef, SearchStats, UnassignedReason, VrpSolution};

/// Real leg values of one solver profile, as row-major location
/// matrices of the problem's size.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProfileLegs<'a> {
    /// Distance per leg; the profile's own `distances` when absent.
    pub distance: Option<&'a [f64]>,
    /// Money per leg; none is reported when absent.
    pub money: Option<&'a [f64]>,
}

/// What [`build_plan`] knows beyond the problem and the solution.
#[derive(Debug, Clone, Default)]
pub struct PlanContext<'a> {
    /// Position per matrix location: `(x, y)`, or `(lon, lat)` on a map.
    /// Empty when the problem has none.
    pub coordinates: &'a [(f64, f64)],
    /// Leg values per solver profile; profiles beyond its length use the
    /// solver matrices.
    pub legs: &'a [ProfileLegs<'a>],
    /// Ids of the vehicles of each vehicle type, in vehicle order. A
    /// type without ids names its vehicles after itself.
    pub vehicle_ids: &'a [Vec<String>],
    /// Money charged once per used vehicle of each vehicle type, added
    /// to the route's money.
    pub vehicle_money: &'a [f64],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopType {
    Start,
    Job,
    Pickup,
    Delivery,
    Reload,
    Break,
    End,
}

impl StopType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Job => "job",
            Self::Pickup => "pickup",
            Self::Delivery => "delivery",
            Self::Reload => "reload",
            Self::Break => "break",
            Self::End => "end",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "start" => Self::Start,
            "job" => Self::Job,
            "pickup" => Self::Pickup,
            "delivery" => Self::Delivery,
            "reload" => Self::Reload,
            "break" => Self::Break,
            "end" => Self::End,
            _ => return None,
        })
    }
}

/// One entry of a route's timetable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanStop {
    #[serde(rename = "type")]
    pub kind: StopType,
    /// Name of the job, shipment or depot; empty for a break and for
    /// the open end of a route.
    pub id: String,
    /// Index into the problem's clients, for `job` stops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<usize>,
    /// Index into the problem's shipments, for `pickup` and `delivery`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shipment: Option<usize>,
    /// Index into the problem's depots, for `start`, `reload` and `end`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depot: Option<usize>,
    /// Matrix location.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location_index: Option<usize>,
    /// `[x, y]`, or `[lon, lat]` on a map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<[f64; 2]>,
    pub arrival_s: f64,
    /// Start of service, after any waiting.
    pub start_s: f64,
    pub departure_s: f64,
    pub waiting_s: f64,
    pub service_s: f64,
    /// Load on board when leaving, per load dimension.
    pub load: Vec<f64>,
    /// Distance travelled so far on the route.
    pub distance_m: f64,
    /// Time spent driving so far on the route.
    pub travel_time_s: f64,
    /// Money spent so far on the route, with a cost model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub money: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanRoute {
    /// Id of the vehicle.
    pub vehicle: String,
    /// Name of the vehicle type.
    pub vehicle_type: String,
    pub vehicle_type_index: usize,
    /// Index of the vehicle among those of its type.
    pub vehicle_index: usize,
    /// Name of the routing profile.
    pub profile: String,
    pub stops: Vec<PlanStop>,
    pub distance_m: f64,
    /// Time from departure to return: driving, service, waiting, breaks.
    pub duration_s: f64,
    pub travel_time_s: f64,
    pub service_s: f64,
    pub waiting_s: f64,
    pub overtime_s: f64,
    pub start_s: f64,
    pub end_s: f64,
    /// Trips; more than one when the vehicle reloads.
    pub trips: usize,
    /// Jobs and shipment stops served.
    pub stop_count: usize,
    /// Amounts taken from the depots, per load dimension.
    pub delivery: Vec<f64>,
    /// Amounts brought back to the depots, per load dimension.
    pub pickup: Vec<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub money: Option<f64>,
    /// What the solver minimized for this route.
    pub cost: f64,
    /// Path of the route as `[x, y]` positions, when requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<Vec<[f64; 2]>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanUnassigned {
    /// `job` or `shipment`.
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
    /// Index into the problem's clients or shipments.
    pub index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<[f64; 2]>,
    pub reason: UnassignedReason,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanSummary {
    pub routes: usize,
    pub unassigned: usize,
    pub distance_m: f64,
    pub duration_s: f64,
    pub travel_time_s: f64,
    pub service_s: f64,
    pub waiting_s: f64,
    pub overtime_s: f64,
    /// Longest route duration.
    pub makespan_s: f64,
    pub delivery: Vec<f64>,
    pub pickup: Vec<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub money: Option<f64>,
    /// The solver's objective: route costs plus uncollected prizes.
    pub cost: f64,
}

/// Routes with timetables, what was left out, and totals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    /// Whether every required job is served.
    pub feasible: bool,
    pub summary: PlanSummary,
    pub routes: Vec<PlanRoute>,
    pub unassigned: Vec<PlanUnassigned>,
    pub stats: SearchStats,
}

fn position(coordinates: &[(f64, f64)], location: Option<usize>) -> Option<[f64; 2]> {
    let (x, y) = *coordinates.get(location?)?;
    Some([x, y])
}

fn named(name: &str, fallback: impl FnOnce() -> String) -> String {
    if name.is_empty() {
        fallback()
    } else {
        name.to_owned()
    }
}

/// Name of client `index`: its `name`, or its number counted from 1.
pub fn client_id(problem: &VrpProblem, index: usize) -> String {
    named(&problem.clients[index].name, || (index + 1).to_string())
}

/// Name of shipment `index`: its `name`, or `shipment-<n>` from 1.
pub fn shipment_id(problem: &VrpProblem, index: usize) -> String {
    named(&problem.shipments[index].name, || {
        format!("shipment-{}", index + 1)
    })
}

fn depot_id(problem: &VrpProblem, index: usize) -> String {
    named(&problem.depots[index].name, || {
        format!("depot-{}", index + 1)
    })
}

/// Joins a solution with its problem and the context.
pub fn build_plan(problem: &VrpProblem, solution: &VrpSolution, context: &PlanContext<'_>) -> Plan {
    let size = problem
        .profiles
        .first()
        .map_or(0, |profile| profile.distances.size);
    let dims = problem
        .vehicle_types
        .iter()
        .map(|vehicle| vehicle.capacity.len())
        .chain(
            problem
                .clients
                .iter()
                .map(|client| client.delivery.len().max(client.pickup.len())),
        )
        .chain(
            problem
                .shipments
                .iter()
                .map(|shipment| shipment.amount.len()),
        )
        .max()
        .unwrap_or(0);
    let mut summary = PlanSummary {
        delivery: vec![0.0; dims],
        pickup: vec![0.0; dims],
        cost: solution.cost,
        unassigned: solution.unassigned.len(),
        ..PlanSummary::default()
    };
    let mut routes = Vec::with_capacity(solution.routes.len());
    for route in &solution.routes {
        let vehicle_type = &problem.vehicle_types[route.vehicle_type];
        let legs = context
            .legs
            .get(vehicle_type.profile)
            .copied()
            .unwrap_or_default();
        let type_name = named(&vehicle_type.name, || {
            format!("vehicle-type-{}", route.vehicle_type + 1)
        });
        let vehicle = context
            .vehicle_ids
            .get(route.vehicle_type)
            .and_then(|ids| ids.get(route.vehicle))
            .cloned()
            .unwrap_or_else(|| {
                if vehicle_type.count == 1 {
                    type_name.clone()
                } else {
                    format!("{type_name}-{}", route.vehicle + 1)
                }
            });
        let fixed_money = context.vehicle_money.get(route.vehicle_type).copied();
        let mut money = legs.money.map(|_| fixed_money.unwrap_or(0.0));
        let mut distance = 0.0;
        let mut travel = 0.0;
        let mut service_total = 0.0;
        let mut previous: Option<(Option<usize>, f64)> = None;
        let mut delivery = vec![0.0; dims];
        let mut pickup = vec![0.0; dims];
        let mut stop_count = 0;
        let mut stops = Vec::with_capacity(route.visits.len());
        for visit in &route.visits {
            if let Some((from, departed)) = previous {
                travel += (visit.arrival - departed).max(0.0);
                if let (Some(from), Some(to)) = (from, visit.location)
                    && !matches!(visit.activity, Activity::Break { .. })
                {
                    let leg = from * size + to;
                    match legs.distance {
                        Some(values) => distance += values[leg],
                        None => distance = visit.distance,
                    }
                    if let (Some(total), Some(values)) = (money.as_mut(), legs.money) {
                        *total += values[leg];
                    }
                }
            }
            let (kind, id, job, shipment, depot) = match visit.activity {
                Activity::Start { depot } => (
                    StopType::Start,
                    depot
                        .map(|depot| depot_id(problem, depot))
                        .unwrap_or_default(),
                    None,
                    None,
                    depot,
                ),
                Activity::End { depot } => (
                    StopType::End,
                    depot
                        .map(|depot| depot_id(problem, depot))
                        .unwrap_or_default(),
                    None,
                    None,
                    depot,
                ),
                Activity::Reload { depot } => (
                    StopType::Reload,
                    depot_id(problem, depot),
                    None,
                    None,
                    Some(depot),
                ),
                Activity::Client { client } => {
                    let details = &problem.clients[client];
                    for (total, amount) in delivery.iter_mut().zip(&details.delivery) {
                        *total += amount;
                    }
                    for (total, amount) in pickup.iter_mut().zip(&details.pickup) {
                        *total += amount;
                    }
                    stop_count += 1;
                    (
                        StopType::Job,
                        client_id(problem, client),
                        Some(client),
                        None,
                        None,
                    )
                }
                Activity::Pickup { shipment } => {
                    stop_count += 1;
                    (
                        StopType::Pickup,
                        shipment_id(problem, shipment),
                        None,
                        Some(shipment),
                        None,
                    )
                }
                Activity::Delivery { shipment } => {
                    stop_count += 1;
                    (
                        StopType::Delivery,
                        shipment_id(problem, shipment),
                        None,
                        Some(shipment),
                        None,
                    )
                }
                Activity::Break { .. } => (StopType::Break, String::new(), None, None, None),
            };
            let service = (visit.departure - visit.start).max(0.0);
            service_total += service;
            stops.push(PlanStop {
                kind,
                id,
                job,
                shipment,
                depot,
                location_index: visit.location,
                location: position(context.coordinates, visit.location),
                arrival_s: visit.arrival,
                start_s: visit.start,
                departure_s: visit.departure,
                waiting_s: visit.waiting,
                service_s: service,
                load: visit.load.clone(),
                distance_m: distance,
                travel_time_s: travel,
                money,
            });
            // A break is taken where the vehicle stands.
            let from = match visit.activity {
                Activity::Break { .. } => previous.and_then(|(from, _)| from),
                _ => visit.location,
            };
            previous = Some((from, visit.departure));
        }
        summary.distance_m += distance;
        summary.duration_s += route.duration;
        summary.travel_time_s += travel;
        summary.service_s += service_total;
        summary.waiting_s += route.waiting;
        summary.overtime_s += route.overtime;
        summary.makespan_s = summary.makespan_s.max(route.duration);
        for dim in 0..dims {
            summary.delivery[dim] += delivery[dim];
            summary.pickup[dim] += pickup[dim];
        }
        if let Some(money) = money {
            *summary.money.get_or_insert(0.0) += money;
        }
        routes.push(PlanRoute {
            vehicle,
            vehicle_type: type_name,
            vehicle_type_index: route.vehicle_type,
            vehicle_index: route.vehicle,
            profile: problem.profiles[vehicle_type.profile].name.clone(),
            stops,
            distance_m: distance,
            duration_s: route.duration,
            travel_time_s: travel,
            service_s: service_total,
            waiting_s: route.waiting,
            overtime_s: route.overtime,
            start_s: route.start_time,
            end_s: route.end_time,
            trips: route.trips,
            stop_count,
            delivery,
            pickup,
            money,
            cost: route.cost,
            geometry: None,
        });
    }
    summary.routes = routes.len();
    let unassigned = solution
        .unassigned
        .iter()
        .map(|entry| match entry.job {
            JobRef::Client(index) => PlanUnassigned {
                kind: "job".to_owned(),
                id: client_id(problem, index),
                index,
                location: position(context.coordinates, Some(problem.clients[index].location)),
                reason: entry.reason,
            },
            JobRef::Shipment(index) => PlanUnassigned {
                kind: "shipment".to_owned(),
                id: shipment_id(problem, index),
                index,
                location: position(
                    context.coordinates,
                    Some(problem.shipments[index].pickup.location),
                ),
                reason: entry.reason,
            },
        })
        .collect();
    Plan {
        feasible: solution.feasible,
        summary,
        routes,
        unassigned,
        stats: solution.stats.clone(),
    }
}

impl UnassignedReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoCompatibleVehicle => "no_compatible_vehicle",
            Self::NotProfitable => "not_profitable",
            Self::GroupAlternative => "group_alternative",
            Self::GroupUnserved => "group_unserved",
            Self::Capacity => "capacity",
            Self::Time => "time",
            Self::Distance => "distance",
            Self::Unreachable => "unreachable",
        }
    }
}
