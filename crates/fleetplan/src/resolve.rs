//! Turns a request into a solver problem over a list of positions, with
//! everything but the matrices filled in.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use netweevil_h3::{CellIndex, CellLayer, cell_center};
use netweevil_query::CostModel;
use netweevil_vrp::{
    Break, Client, ClientGroup, Depot, InitialRoute, Shipment, ShipmentStop, Stop, TimeWindow,
    VehicleType, VrpProblem,
};

use crate::request::*;

/// Most jobs one cell layer may generate.
pub const MAX_LAYER_JOBS: usize = 200_000;

/// How the legs of a solver profile are routed.
#[derive(Debug, Clone)]
pub(crate) struct RoutingKey {
    pub(crate) profile_id: Option<String>,
    pub(crate) cost_model: Option<CostModel>,
}

/// A request with ids resolved to solver indices. `problem.profiles` is
/// empty until the matrices are built.
pub(crate) struct Resolved {
    pub(crate) problem: VrpProblem,
    /// `(lon, lat)` per matrix location.
    pub(crate) points: Vec<(f64, f64)>,
    /// One per solver profile.
    pub(crate) routing: Vec<RoutingKey>,
    pub(crate) vehicle_ids: Vec<Vec<String>>,
    /// Cell of each client that came from a layer, with the layer's
    /// amount it carries.
    pub(crate) client_cells: Vec<Option<(CellIndex, f64)>>,
    pub(crate) initial_routes: Vec<InitialRoute>,
}

fn check_position(what: &str, lon: f64, lat: f64) -> Result<()> {
    ensure!(
        lon.is_finite()
            && lat.is_finite()
            && (-180.0..=180.0).contains(&lon)
            && (-90.0..=90.0).contains(&lat),
        "{what} has an invalid position ({lon}, {lat})"
    );
    Ok(())
}

#[derive(Default)]
struct Points {
    points: Vec<(f64, f64)>,
    seen: BTreeMap<(u64, u64), usize>,
}

impl Points {
    fn add(&mut self, what: &str, lon: f64, lat: f64) -> Result<usize> {
        check_position(what, lon, lat)?;
        let next = self.points.len();
        let index = *self
            .seen
            .entry((lon.to_bits(), lat.to_bits()))
            .or_insert(next);
        if index == next {
            self.points.push((lon, lat));
        }
        Ok(index)
    }
}

fn window(window: &Window, what: &str) -> Result<TimeWindow> {
    ensure!(
        window.earliest_s.is_finite() && window.latest_s.is_none_or(|latest| latest.is_finite()),
        "{what}: a time window is not finite"
    );
    ensure!(
        window
            .latest_s
            .is_none_or(|latest| latest >= window.earliest_s),
        "{what}: a time window ends before it starts"
    );
    Ok(TimeWindow {
        earliest: window.earliest_s,
        latest: window.latest_s,
    })
}

fn windows(list: &[Window], what: &str) -> Result<Vec<TimeWindow>> {
    list.iter().map(|item| window(item, what)).collect()
}

fn unique<'a>(what: &str, ids: impl Iterator<Item = &'a str>) -> Result<()> {
    let mut seen = std::collections::BTreeSet::new();
    for id in ids {
        ensure!(!id.is_empty(), "{what} needs a non-empty id");
        ensure!(seen.insert(id), "{what} '{id}' is listed twice");
    }
    Ok(())
}

fn column_of(layer: &CellLayer, column: &str) -> Result<usize> {
    layer.column_index(column).with_context(|| {
        format!(
            "layer '{}' has no column '{column}' (columns: {})",
            layer.layer_id,
            layer.columns.join(", ")
        )
    })
}

pub(crate) fn resolve(
    request: &VrpRequest,
    layer: &dyn Fn(&str) -> Result<CellLayer>,
) -> Result<Resolved> {
    let fleet = &request.fleet;
    ensure!(
        !fleet.vehicle_types.is_empty(),
        "the fleet has no vehicle types"
    );
    unique("depot", fleet.depots.iter().map(|depot| depot.id.as_str()))?;
    unique(
        "vehicle type",
        fleet
            .vehicle_types
            .iter()
            .map(|vehicle| vehicle.type_id.as_str()),
    )?;
    unique(
        "vehicle",
        fleet.vehicles.iter().map(|vehicle| vehicle.id.as_str()),
    )?;
    unique(
        "job",
        request.jobs.iter().map(|job| job.id.as_str()).chain(
            request
                .shipments
                .iter()
                .map(|shipment| shipment.id.as_str()),
        ),
    )?;

    let mut points = Points::default();
    let mut depots = Vec::with_capacity(fleet.depots.len());
    for depot in &fleet.depots {
        let what = format!("depot '{}'", depot.id);
        ensure!(
            depot.service_s.is_finite() && depot.service_s >= 0.0,
            "{what}: service_s must be a non-negative number"
        );
        depots.push(Depot {
            name: depot.id.clone(),
            location: points.add(&what, depot.lon, depot.lat)?,
            time_window: depot
                .time_window
                .as_ref()
                .map(|item| window(item, &what))
                .transpose()?,
            service_duration: depot.service_s,
        });
    }
    let named_depots = depots.len();
    let depot_index = |id: &str, what: &str| -> Result<usize> {
        fleet
            .depots
            .iter()
            .position(|depot| depot.id == id)
            .with_context(|| format!("{what}: unknown depot '{id}'"))
    };

    // Routing: one solver profile per street profile and cost model.
    let mut routing: Vec<RoutingKey> = Vec::new();
    let mut type_profile = Vec::with_capacity(fleet.vehicle_types.len());
    for vehicle in &fleet.vehicle_types {
        let what = format!("vehicle type '{}'", vehicle.type_id);
        if let Some(model) = &vehicle.cost_model {
            model.validate().with_context(|| what.clone())?;
        }
        if matches!(
            request.objective.minimize,
            Minimize::Money | Minimize::Generalized
        ) {
            ensure!(
                vehicle.cost_model.is_some(),
                "{what}: a money or generalized objective needs a cost_model"
            );
        }
        let position = routing.iter().position(|key| {
            key.profile_id == vehicle.profile_id && key.cost_model == vehicle.cost_model
        });
        type_profile.push(match position {
            Some(index) => index,
            None => {
                routing.push(RoutingKey {
                    profile_id: vehicle.profile_id.clone(),
                    cost_model: vehicle.cost_model.clone(),
                });
                routing.len() - 1
            }
        });
    }

    // Solver vehicle types: the counted vehicles of each fleet type, and
    // its listed vehicles grouped by where they stand.
    let mut vehicle_types: Vec<VehicleType> = Vec::new();
    let mut vehicle_ids: Vec<Vec<String>> = Vec::new();
    let mut solver_types_of: Vec<Vec<usize>> = vec![Vec::new(); fleet.vehicle_types.len()];
    let mut listed: Vec<Vec<&netweevil_query::DispatchVehicle>> =
        vec![Vec::new(); fleet.vehicle_types.len()];
    for vehicle in &fleet.vehicles {
        let index = match &vehicle.vehicle_type {
            Some(type_id) => fleet
                .vehicle_types
                .iter()
                .position(|candidate| candidate.type_id == *type_id)
                .with_context(|| {
                    format!("vehicle '{}': unknown vehicle type '{type_id}'", vehicle.id)
                })?,
            None => 0,
        };
        listed[index].push(vehicle);
    }
    let per_hour = 1.0 / 3600.0;
    for (index, vehicle) in fleet.vehicle_types.iter().enumerate() {
        let what = format!("vehicle type '{}'", vehicle.type_id);
        if vehicle.max_distance_m.is_some() {
            ensure!(
                request.objective.minimize == Minimize::Distance,
                "{what}: max_distance_m needs objective.minimize = distance"
            );
        }
        let reload_depots = vehicle
            .reload_depots
            .iter()
            .map(|id| depot_index(id, &what))
            .collect::<Result<Vec<_>>>()?;
        let template = VehicleType {
            name: vehicle.type_id.clone(),
            count: 0,
            capacity: vehicle.capacity.clone(),
            start_depot: None,
            end_depot: None,
            fixed_cost: vehicle.fixed_cost,
            shift: vehicle
                .shift
                .as_ref()
                .map(|item| window(item, &what))
                .transpose()?,
            latest_start: vehicle.latest_start_s,
            shift_duration: vehicle.max_duration_s,
            max_overtime: vehicle.max_overtime_s,
            unit_overtime_cost: vehicle.overtime_cost_per_hour * per_hour,
            max_distance: vehicle.max_distance_m,
            unit_distance_cost: 1.0,
            unit_duration_cost: vehicle.cost_per_hour * per_hour,
            profile: type_profile[index],
            initial_load: vehicle.initial_load.clone(),
            reload_depots,
            max_reloads: vehicle.max_reloads,
            skills: vehicle.skills.clone(),
            max_stops: vehicle.max_stops,
            breaks: vehicle
                .breaks
                .iter()
                .map(|item| Break {
                    earliest: item.earliest_s,
                    latest: item.latest_s,
                    duration: item.duration_s,
                })
                .collect(),
        };
        let end_of = |start: usize| -> Result<Option<usize>> {
            if vehicle.open_end {
                ensure!(
                    vehicle.end_depot.is_none(),
                    "{what}: give end_depot or open_end, not both"
                );
                return Ok(None);
            }
            match &vehicle.end_depot {
                Some(id) => Ok(Some(depot_index(id, &what)?)),
                None => Ok(Some(start)),
            }
        };
        let count = vehicle.count.unwrap_or(usize::from(
            vehicle.depot.is_some() && listed[index].is_empty(),
        ));
        if count > 0 {
            let depot = vehicle
                .depot
                .as_deref()
                .with_context(|| format!("{what}: counted vehicles need a depot"))?;
            let start = depot_index(depot, &what)?;
            solver_types_of[index].push(vehicle_types.len());
            vehicle_ids.push(if count == 1 {
                vec![vehicle.type_id.clone()]
            } else {
                (1..=count)
                    .map(|number| format!("{}-{number}", vehicle.type_id))
                    .collect()
            });
            vehicle_types.push(VehicleType {
                count,
                start_depot: Some(start),
                end_depot: end_of(start)?,
                ..template.clone()
            });
        }
        let mut by_position: Vec<(usize, usize)> = Vec::new();
        for item in &listed[index] {
            let label = format!("vehicle '{}'", item.id);
            let location = points.add(&label, item.lon, item.lat)?;
            let solver_type = match by_position.iter().find(|entry| entry.0 == location) {
                Some(entry) => entry.1,
                None => {
                    // The position becomes a depot of its own.
                    let start = match depots[named_depots..]
                        .iter()
                        .position(|depot| depot.location == location)
                    {
                        Some(position) => named_depots + position,
                        None => {
                            depots.push(Depot {
                                name: item.id.clone(),
                                location,
                                time_window: None,
                                service_duration: 0.0,
                            });
                            depots.len() - 1
                        }
                    };
                    solver_types_of[index].push(vehicle_types.len());
                    vehicle_ids.push(Vec::new());
                    vehicle_types.push(VehicleType {
                        start_depot: Some(start),
                        end_depot: end_of(start)?,
                        ..template.clone()
                    });
                    by_position.push((location, vehicle_types.len() - 1));
                    vehicle_types.len() - 1
                }
            };
            vehicle_types[solver_type].count += 1;
            vehicle_ids[solver_type].push(item.id.clone());
        }
        ensure!(
            !solver_types_of[index].is_empty(),
            "{what} has no vehicles: give it a depot, a count or listed vehicles"
        );
    }
    let allowed = |list: &Option<Vec<String>>, what: &str| -> Result<Option<Vec<usize>>> {
        let Some(list) = list else {
            return Ok(None);
        };
        let mut types = Vec::new();
        for type_id in list {
            let index = fleet
                .vehicle_types
                .iter()
                .position(|vehicle| vehicle.type_id == *type_id)
                .with_context(|| format!("{what}: unknown vehicle type '{type_id}'"))?;
            types.extend(solver_types_of[index].iter().copied());
        }
        Ok(Some(types))
    };

    let mut clients = Vec::with_capacity(request.jobs.len());
    let mut client_cells = Vec::with_capacity(request.jobs.len());
    let mut groups: Vec<ClientGroup> = Vec::new();
    for job in &request.jobs {
        let what = format!("job '{}'", job.id);
        let group = match &job.group {
            Some(name) => Some(match groups.iter().position(|group| group.name == *name) {
                Some(index) => index,
                None => {
                    groups.push(ClientGroup {
                        name: name.clone(),
                        clients: Vec::new(),
                        required: false,
                    });
                    groups.len() - 1
                }
            }),
            None => None,
        };
        if let Some(group) = group {
            groups[group].clients.push(clients.len());
            groups[group].required |= job.required;
        }
        clients.push(Client {
            name: job.id.clone(),
            location: points.add(&what, job.lon, job.lat)?,
            delivery: job.delivery.clone(),
            pickup: job.pickup.clone(),
            service_duration: job.service_s,
            time_windows: windows(&job.time_windows, &what)?,
            release_time: job.release_s,
            prize: job.prize,
            required: job.required,
            group,
            skills: job.skills.clone(),
            allowed_vehicle_types: allowed(&job.vehicle_types, &what)?,
            soft_latest: job.soft_latest_s,
            lateness_cost: job.lateness_cost,
        });
        client_cells.push(None);
    }
    for (index, source) in request.job_layers.iter().enumerate() {
        let what = format!("job layer {index} ('{}')", source.layer_id);
        let cells = layer(&source.layer_id).with_context(|| what.clone())?;
        ensure!(
            source.column.is_some() || source.pickup_column.is_some(),
            "{what}: a column or a pickup_column is needed"
        );
        ensure!(
            source.max_amount.is_none_or(|limit| limit > 0.0),
            "{what}: max_amount must be positive"
        );
        let delivery_at = source
            .column
            .as_deref()
            .map(|column| column_of(&cells, column))
            .transpose()?;
        let pickup_at = source
            .pickup_column
            .as_deref()
            .map(|column| column_of(&cells, column))
            .transpose()?;
        let time_windows = windows(&source.time_windows, &what)?;
        let amounts = |value: f64| {
            let mut amounts = vec![0.0; source.dimension + 1];
            amounts[source.dimension] = value;
            amounts
        };
        let before = clients.len();
        for (cell, values) in &cells.cells {
            let value = |at: Option<usize>| {
                at.and_then(|at| values[at])
                    .filter(|value| value.is_finite() && *value > 0.0)
                    .unwrap_or(0.0)
            };
            let (delivery, pickup) = (value(delivery_at), value(pickup_at));
            let total = delivery.max(pickup);
            if total <= 0.0 {
                continue;
            }
            let parts = match source.max_amount {
                Some(limit) => (total / limit).ceil().max(1.0) as usize,
                None => 1,
            };
            ensure!(
                clients.len() - before + parts <= MAX_LAYER_JOBS,
                "{what}: more than {MAX_LAYER_JOBS} jobs; raise max_amount or use a coarser layer"
            );
            let [lon, lat] = cell_center(*cell);
            let location = points.add(&what, lon, lat)?;
            for part in 0..parts {
                let share = 1.0 / parts as f64;
                let (delivery, pickup) = (delivery * share, pickup * share);
                let amount = delivery.max(pickup);
                clients.push(Client {
                    name: if parts == 1 {
                        format!("{}{cell}", source.id_prefix)
                    } else {
                        format!("{}{cell}#{}", source.id_prefix, part + 1)
                    },
                    location,
                    delivery: if delivery_at.is_some() {
                        amounts(delivery)
                    } else {
                        Vec::new()
                    },
                    pickup: if pickup_at.is_some() {
                        amounts(pickup)
                    } else {
                        Vec::new()
                    },
                    service_duration: source.service_s + source.service_s_per_unit * amount,
                    time_windows: time_windows.clone(),
                    required: source.required,
                    prize: source.prize_per_unit * amount,
                    skills: source.skills.clone(),
                    ..Client::default()
                });
                client_cells.push(Some((*cell, amount)));
            }
        }
    }
    unique("job", clients.iter().map(|client| client.name.as_str()))
        .context("ids of layer jobs collide with other jobs; set id_prefix")?;

    let mut shipments = Vec::with_capacity(request.shipments.len());
    for shipment in &request.shipments {
        let what = format!("shipment '{}'", shipment.id);
        let mut end = |end: &ShipmentEnd, kind: &str| -> Result<ShipmentStop> {
            let what = format!("{what} {kind}");
            Ok(ShipmentStop {
                location: points.add(&what, end.lon, end.lat)?,
                service_duration: end.service_s,
                time_windows: windows(&end.time_windows, &what)?,
                ..ShipmentStop::default()
            })
        };
        shipments.push(Shipment {
            name: shipment.id.clone(),
            pickup: end(&shipment.pickup, "pickup")?,
            delivery: end(&shipment.delivery, "delivery")?,
            amount: shipment.amount.clone(),
            prize: shipment.prize,
            required: shipment.required,
            skills: shipment.skills.clone(),
            allowed_vehicle_types: allowed(&shipment.vehicle_types, &what)?,
        });
    }
    ensure!(
        !clients.is_empty() || !shipments.is_empty(),
        "the request has no jobs"
    );

    // Warm start by ids.
    let mut initial_routes = Vec::with_capacity(request.initial_solution.len());
    for route in &request.initial_solution {
        let vehicle_type = vehicle_ids
            .iter()
            .position(|ids| ids.contains(&route.vehicle))
            .or_else(|| {
                fleet
                    .vehicle_types
                    .iter()
                    .position(|vehicle| vehicle.type_id == route.vehicle)
                    .and_then(|index| solver_types_of[index].first().copied())
            })
            .with_context(|| format!("initial_solution: unknown vehicle '{}'", route.vehicle))?;
        let mut picked = std::collections::BTreeSet::new();
        let mut stops = Vec::with_capacity(route.stops.len());
        for id in &route.stops {
            if let Some(index) = clients.iter().position(|client| client.name == *id) {
                stops.push(Stop::Client(index));
            } else if let Some(index) = shipments.iter().position(|item| item.name == *id) {
                stops.push(if picked.insert(index) {
                    Stop::Pickup(index)
                } else {
                    Stop::Delivery(index)
                });
            } else {
                bail!("initial_solution: unknown job '{id}'");
            }
        }
        initial_routes.push(InitialRoute {
            vehicle_type,
            stops,
        });
    }

    Ok(Resolved {
        problem: VrpProblem {
            profiles: Vec::new(),
            depots,
            vehicle_types,
            clients,
            shipments,
            groups,
            objective: netweevil_vrp::Objective {
                makespan_cost: request.objective.makespan_cost,
            },
        },
        points: points.points,
        routing,
        vehicle_ids,
        client_cells,
        initial_routes,
    })
}
