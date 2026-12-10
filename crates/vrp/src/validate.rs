//! Independent check of a solution against a problem.
//!
//! Nothing here shares code with the search: every quantity is recomputed
//! from the request and the reported timetables. Tests run it on every
//! solution, and callers can use it on solutions from any source.

use crate::model::{TimeWindow, VehicleType, VrpProblem};
use crate::solution::{Activity, JobRef, RouteResult, Visit, VrpSolution};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViolationKind {
    /// Malformed route: bad indices, wrong ends, repeated stops.
    Structure,
    Capacity,
    TimeWindow,
    /// Timetable entries that do not follow from one another.
    Schedule,
    Shift,
    Distance,
    Precedence,
    Skill,
    Group,
    Break,
    Reload,
    StopLimit,
    Unreachable,
    /// Reported totals or costs differ from the recomputed ones.
    Accounting,
    /// The unassigned list or the feasibility flag is wrong.
    Unassigned,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Violation {
    /// Index into the solution's routes, when the problem is in a route.
    pub route: Option<usize>,
    pub kind: ViolationKind,
    pub message: String,
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * (1.0 + a.abs().max(b.abs()))
}

fn at_most(a: f64, b: f64) -> bool {
    a <= b + 1e-6 * (1.0 + a.abs().max(b.abs()))
}

struct Checker<'a> {
    problem: &'a VrpProblem,
    dims: usize,
    violations: Vec<Violation>,
}

impl Checker<'_> {
    fn report(&mut self, route: Option<usize>, kind: ViolationKind, message: String) {
        self.violations.push(Violation {
            route,
            kind,
            message,
        });
    }

    fn in_windows(windows: &[TimeWindow], time: f64) -> bool {
        windows.is_empty()
            || windows.iter().any(|window| {
                at_most(window.earliest, time)
                    && window.latest.is_none_or(|latest| at_most(time, latest))
            })
    }

    /// Travel duration of a leg leaving at `departure`.
    fn travel(
        &self,
        profile: usize,
        from: Option<usize>,
        to: Option<usize>,
        departure: f64,
    ) -> f64 {
        let (Some(from), Some(to)) = (from, to) else {
            return 0.0;
        };
        let profile = &self.problem.profiles[profile];
        let mut slices: Vec<_> = profile.time_slices.iter().collect();
        slices.sort_by(|a, b| a.start.total_cmp(&b.start));
        let base = profile.durations.get(from, to);
        let mut value = base;
        for slice in slices {
            if slice.start > departure {
                break;
            }
            value = match (&slice.durations, slice.duration_factor) {
                (Some(matrix), _) => matrix.get(from, to),
                (None, factor) => base * factor.unwrap_or(1.0),
            };
        }
        value
    }

    fn padded(&self, values: &[f64]) -> Vec<f64> {
        let mut result = values.to_vec();
        result.resize(self.dims, 0.0);
        result
    }

    fn skills_ok(&self, vt_index: usize, skills: &[String], allowed: Option<&Vec<usize>>) -> bool {
        let vt = &self.problem.vehicle_types[vt_index];
        skills.iter().all(|skill| vt.skills.contains(skill))
            && allowed.is_none_or(|types| types.contains(&vt_index))
    }

    /// Checks one route. Marks served clients and shipments.
    fn route(
        &mut self,
        index: usize,
        route: &RouteResult,
        clients: &mut [usize],
        pickups: &mut [Option<usize>],
        deliveries: &mut [Option<usize>],
    ) -> Option<f64> {
        use ViolationKind as K;
        let problem = self.problem;
        let Some(vt) = problem.vehicle_types.get(route.vehicle_type) else {
            self.report(Some(index), K::Structure, "unknown vehicle type".into());
            return None;
        };
        if route.vehicle >= vt.count {
            self.report(
                Some(index),
                K::Structure,
                "vehicle index beyond the fleet".into(),
            );
        }
        let visits = &route.visits;
        if visits.len() < 3 {
            self.report(Some(index), K::Structure, "route without stops".into());
            return None;
        }
        let first = &visits[0];
        let last = &visits[visits.len() - 1];
        if first.activity
            != (Activity::Start {
                depot: vt.start_depot,
            })
            || last.activity
                != (Activity::End {
                    depot: vt.end_depot,
                })
        {
            self.report(
                Some(index),
                K::Structure,
                "route does not start and end at the vehicle's depots".into(),
            );
            return None;
        }

        // Structure, skills, precedence and the location of every entry.
        let mut stops = 0usize;
        let mut reloads = 0usize;
        let mut breaks_taken: Vec<usize> = Vec::new();
        for (position, visit) in visits.iter().enumerate() {
            let middle = position > 0 && position + 1 < visits.len();
            let expected = match visit.activity {
                Activity::Start { depot } | Activity::End { depot } => {
                    if middle {
                        self.report(Some(index), K::Structure, "depot end inside a route".into());
                    }
                    depot
                        .and_then(|depot| problem.depots.get(depot))
                        .map(|depot| depot.location)
                }
                Activity::Client { client } => {
                    let Some(details) = problem.clients.get(client) else {
                        self.report(
                            Some(index),
                            K::Structure,
                            format!("unknown client {client}"),
                        );
                        return None;
                    };
                    clients[client] += 1;
                    stops += 1;
                    if !self.skills_ok(
                        route.vehicle_type,
                        &details.skills,
                        details.allowed_vehicle_types.as_ref(),
                    ) {
                        self.report(
                            Some(index),
                            K::Skill,
                            format!("vehicle may not serve client {client}"),
                        );
                    }
                    Some(details.location)
                }
                Activity::Pickup { shipment } | Activity::Delivery { shipment } => {
                    let Some(details) = problem.shipments.get(shipment) else {
                        self.report(
                            Some(index),
                            K::Structure,
                            format!("unknown shipment {shipment}"),
                        );
                        return None;
                    };
                    stops += 1;
                    if !self.skills_ok(
                        route.vehicle_type,
                        &details.skills,
                        details.allowed_vehicle_types.as_ref(),
                    ) {
                        self.report(
                            Some(index),
                            K::Skill,
                            format!("vehicle may not carry shipment {shipment}"),
                        );
                    }
                    let is_pickup = matches!(visit.activity, Activity::Pickup { .. });
                    let slot = if is_pickup {
                        &mut pickups[shipment]
                    } else {
                        &mut deliveries[shipment]
                    };
                    if slot.is_some() {
                        self.report(
                            Some(index),
                            K::Structure,
                            format!("shipment {shipment} is handled twice"),
                        );
                    }
                    *slot = Some(index);
                    if !is_pickup && pickups[shipment] != Some(index) {
                        self.report(
                            Some(index),
                            K::Precedence,
                            format!("shipment {shipment} is delivered before it is picked up"),
                        );
                    }
                    Some(if is_pickup {
                        details.pickup.location
                    } else {
                        details.delivery.location
                    })
                }
                Activity::Reload { depot } => {
                    reloads += 1;
                    if !vt.reload_depots.contains(&depot) {
                        self.report(
                            Some(index),
                            K::Reload,
                            format!("vehicle may not reload at depot {depot}"),
                        );
                    }
                    problem.depots.get(depot).map(|depot| depot.location)
                }
                Activity::Break { index: number } => {
                    if number >= vt.breaks.len() || breaks_taken.contains(&number) {
                        self.report(Some(index), K::Break, format!("bad break {number}"));
                        return None;
                    }
                    breaks_taken.push(number);
                    visits[position - 1].location
                }
            };
            if visit.location != expected {
                self.report(
                    Some(index),
                    K::Structure,
                    format!("entry {position} reports the wrong location"),
                );
                return None;
            }
        }
        if vt.max_stops.is_some_and(|limit| stops > limit) {
            self.report(
                Some(index),
                K::StopLimit,
                format!("{stops} stops exceed the limit"),
            );
        }
        if vt.max_reloads.is_some_and(|limit| reloads > limit) {
            self.report(
                Some(index),
                K::Reload,
                format!("{reloads} reloads exceed the limit"),
            );
        }
        if route.trips != reloads + 1 {
            self.report(Some(index), K::Accounting, "wrong trip count".into());
        }

        self.loads(index, vt, visits);
        self.timetable(index, route, vt, &breaks_taken)
    }

    /// Recomputes the load after every entry and compares it with the
    /// capacity and the reported loads.
    fn loads(&mut self, index: usize, vt: &VehicleType, visits: &[Visit]) {
        use ViolationKind as K;
        let problem = self.problem;
        let dims = self.dims;
        let mut capacity = self.padded(&vt.capacity);
        // A vehicle type without a capacity has no load limit.
        if vt.capacity.is_empty() {
            capacity.iter_mut().for_each(|c| *c = f64::INFINITY);
        }
        // Goods from the depot that the stops of the trip starting at
        // `from` need on board.
        let stocked = |checker: &Self, from: usize| -> Vec<f64> {
            let mut total = vec![0.0; dims];
            for visit in &visits[from + 1..] {
                match visit.activity {
                    Activity::Client { client } => {
                        let delivery = checker.padded(&problem.clients[client].delivery);
                        for dim in 0..dims {
                            total[dim] += delivery[dim];
                        }
                    }
                    Activity::Reload { .. } | Activity::End { .. } => break,
                    _ => {}
                }
            }
            total
        };
        let mut in_transit = vec![0.0; dims];
        let mut load = self.padded(&vt.initial_load);
        for (position, visit) in visits.iter().enumerate() {
            match visit.activity {
                Activity::Start { .. } => {
                    let stock = stocked(self, position);
                    for dim in 0..dims {
                        load[dim] += stock[dim];
                    }
                }
                Activity::Reload { .. } => {
                    let stock = stocked(self, position);
                    for dim in 0..dims {
                        load[dim] = in_transit[dim] + stock[dim];
                    }
                }
                Activity::Client { client } => {
                    let details = &problem.clients[client];
                    let delivery = self.padded(&details.delivery);
                    let pickup = self.padded(&details.pickup);
                    for dim in 0..dims {
                        load[dim] += pickup[dim] - delivery[dim];
                    }
                }
                Activity::Pickup { shipment } => {
                    let amount = self.padded(&problem.shipments[shipment].amount);
                    for dim in 0..dims {
                        load[dim] += amount[dim];
                        in_transit[dim] += amount[dim];
                    }
                }
                Activity::Delivery { shipment } => {
                    let amount = self.padded(&problem.shipments[shipment].amount);
                    for dim in 0..dims {
                        load[dim] -= amount[dim];
                        in_transit[dim] -= amount[dim];
                    }
                }
                Activity::Break { .. } | Activity::End { .. } => {}
            }
            for dim in 0..dims {
                if !at_most(load[dim], capacity[dim]) {
                    self.report(
                        Some(index),
                        K::Capacity,
                        format!(
                            "load {} exceeds capacity {} in dimension {dim} at entry {position}",
                            load[dim], capacity[dim]
                        ),
                    );
                    return;
                }
                if !visit
                    .load
                    .get(dim)
                    .is_some_and(|reported| close(*reported, load[dim]))
                {
                    self.report(
                        Some(index),
                        K::Accounting,
                        format!("entry {position} reports the wrong load"),
                    );
                    return;
                }
            }
        }
    }

    /// Checks that the timetable is tight and within every window, and
    /// returns the route's recomputed cost.
    fn timetable(
        &mut self,
        index: usize,
        route: &RouteResult,
        vt: &VehicleType,
        breaks_taken: &[usize],
    ) -> Option<f64> {
        use ViolationKind as K;
        let problem = self.problem;
        let visits = &route.visits;
        let Some(profile) = problem.profiles.get(vt.profile) else {
            self.report(Some(index), K::Structure, "unknown profile".into());
            return None;
        };
        let shift = vt.shift.unwrap_or_default();
        let mut distance = 0.0;
        let mut lateness_cost = 0.0;
        let mut waiting = 0.0;
        for (position, visit) in visits.iter().enumerate() {
            let is_break = matches!(visit.activity, Activity::Break { .. });
            if position > 0 {
                let previous = &visits[position - 1];
                let travel = if is_break {
                    0.0
                } else {
                    if let (Some(from), Some(to)) = (previous.location, visit.location) {
                        let leg = profile.distances.get(from, to);
                        let time = profile.durations.get(from, to);
                        if !(leg.is_finite() && leg >= 0.0 && time.is_finite() && time >= 0.0) {
                            self.report(
                                Some(index),
                                K::Unreachable,
                                format!("no connection into entry {position}"),
                            );
                            return None;
                        }
                        distance += leg;
                    }
                    self.travel(
                        vt.profile,
                        previous.location,
                        visit.location,
                        previous.departure,
                    )
                };
                if !close(visit.arrival, previous.departure + travel) {
                    self.report(
                        Some(index),
                        K::Schedule,
                        format!(
                            "entry {position} arrives at {} but travel puts it at {}",
                            visit.arrival,
                            previous.departure + travel
                        ),
                    );
                }
            }
            if !at_most(visit.arrival, visit.start)
                || !close(visit.waiting, visit.start - visit.arrival)
            {
                self.report(
                    Some(index),
                    K::Schedule,
                    format!("entry {position} starts before it arrives or misreports waiting"),
                );
            }
            waiting += visit.waiting;
            if !close(visit.distance, distance) {
                self.report(
                    Some(index),
                    K::Accounting,
                    format!("entry {position} reports the wrong distance"),
                );
            }
            // Service duration, windows and soft deadline of the entry.
            let (service, windows, soft): (f64, Vec<TimeWindow>, Option<(f64, f64)>) =
                match visit.activity {
                    Activity::Start { .. } | Activity::Reload { .. } | Activity::End { .. } => {
                        let depot = match visit.activity {
                            Activity::Reload { depot } => Some(depot),
                            Activity::Start { depot } | Activity::End { depot } => depot,
                            _ => None,
                        };
                        let details = depot.and_then(|depot| problem.depots.get(depot));
                        let service = match visit.activity {
                            Activity::End { .. } => 0.0,
                            _ => details.map_or(0.0, |depot| depot.service_duration),
                        };
                        (
                            service,
                            details
                                .and_then(|depot| depot.time_window)
                                .into_iter()
                                .collect(),
                            None,
                        )
                    }
                    Activity::Client { client } => {
                        let details = &problem.clients[client];
                        (
                            details.service_duration,
                            details.time_windows.clone(),
                            details
                                .soft_latest
                                .map(|soft| (soft, details.lateness_cost)),
                        )
                    }
                    Activity::Pickup { shipment } | Activity::Delivery { shipment } => {
                        let details = &problem.shipments[shipment];
                        let stop = if matches!(visit.activity, Activity::Pickup { .. }) {
                            &details.pickup
                        } else {
                            &details.delivery
                        };
                        (
                            stop.service_duration,
                            stop.time_windows.clone(),
                            stop.soft_latest.map(|soft| (soft, stop.lateness_cost)),
                        )
                    }
                    Activity::Break { index: number } => {
                        let details = &vt.breaks[number];
                        (
                            details.duration,
                            vec![TimeWindow::new(details.earliest, details.latest)],
                            None,
                        )
                    }
                };
            if !close(visit.departure, visit.start + service) {
                self.report(
                    Some(index),
                    K::Schedule,
                    format!("entry {position} does not leave when its service ends"),
                );
            }
            if !Self::in_windows(&windows, visit.start) {
                self.report(
                    Some(index),
                    if is_break { K::Break } else { K::TimeWindow },
                    format!(
                        "entry {position} starts at {} outside its windows",
                        visit.start
                    ),
                );
            }
            if let Some((soft, cost)) = soft
                && visit.start > soft
            {
                lateness_cost += cost * (visit.start - soft);
            }
            // A trip leaves the depot only once all its clients are released.
            if matches!(
                visit.activity,
                Activity::Start { .. } | Activity::Reload { .. }
            ) {
                for later in &visits[position + 1..] {
                    match later.activity {
                        Activity::Client { client } => {
                            if !at_most(problem.clients[client].release_time, visit.start) {
                                self.report(
                                    Some(index),
                                    K::TimeWindow,
                                    format!("trip leaves before client {client} is released"),
                                );
                            }
                        }
                        Activity::Reload { .. } | Activity::End { .. } => break,
                        _ => {}
                    }
                }
            }
        }
        let start = visits[0].start;
        let end = visits[visits.len() - 1].start;
        if !at_most(shift.earliest, start)
            || !shift.latest.is_none_or(|latest| at_most(end, latest))
            || !vt.latest_start.is_none_or(|latest| at_most(start, latest))
            || !at_most(shift.earliest, end)
        {
            self.report(
                Some(index),
                K::Shift,
                "route runs outside the vehicle's shift".into(),
            );
        }
        for (number, details) in vt.breaks.iter().enumerate() {
            if start <= details.latest && details.latest < end && !breaks_taken.contains(&number) {
                self.report(
                    Some(index),
                    K::Break,
                    format!("break {number} was not taken"),
                );
            }
        }
        let duration = end - start;
        let overtime = match vt.shift_duration {
            Some(nominal) => (duration - nominal).max(0.0),
            None => 0.0,
        };
        if !at_most(overtime, vt.max_overtime) {
            self.report(
                Some(index),
                K::Shift,
                format!("duration {duration} exceeds the shift duration and overtime"),
            );
        }
        if vt
            .max_distance
            .is_some_and(|limit| !at_most(distance, limit))
        {
            self.report(
                Some(index),
                K::Distance,
                format!("distance {distance} exceeds the limit"),
            );
        }
        let cost = vt.fixed_cost
            + vt.unit_distance_cost * distance
            + vt.unit_duration_cost * duration
            + vt.unit_overtime_cost * overtime
            + lateness_cost;
        if !close(route.distance, distance)
            || !close(route.duration, duration)
            || !close(route.start_time, start)
            || !close(route.end_time, end)
            || !close(route.overtime, overtime)
            || !close(route.waiting, waiting)
            || !close(route.cost, cost)
        {
            self.report(
                Some(index),
                K::Accounting,
                format!(
                    "route totals differ: distance {distance}, duration {duration}, cost {cost}"
                ),
            );
        }
        Some(cost)
    }
}

/// Rechecks a solution from scratch. An empty result means the solution
/// is consistent with the problem: every route respects every constraint
/// and all reported times, loads, totals and costs are right.
pub fn validate(problem: &VrpProblem, solution: &VrpSolution) -> Vec<Violation> {
    use ViolationKind as K;
    let dims = problem
        .clients
        .iter()
        .map(|client| client.delivery.len().max(client.pickup.len()))
        .chain(
            problem
                .shipments
                .iter()
                .map(|shipment| shipment.amount.len()),
        )
        .chain(
            problem
                .vehicle_types
                .iter()
                .map(|vehicle| vehicle.capacity.len().max(vehicle.initial_load.len())),
        )
        .max()
        .unwrap_or(0);
    let mut checker = Checker {
        problem,
        dims,
        violations: Vec::new(),
    };
    let mut clients = vec![0usize; problem.clients.len()];
    let mut pickups = vec![None; problem.shipments.len()];
    let mut deliveries = vec![None; problem.shipments.len()];
    let mut cost = 0.0;
    let mut makespan = 0.0f64;
    let mut vehicles: Vec<(usize, usize)> = Vec::new();
    for (index, route) in solution.routes.iter().enumerate() {
        if vehicles.contains(&(route.vehicle_type, route.vehicle)) {
            checker.report(
                Some(index),
                K::Structure,
                "vehicle drives two routes".into(),
            );
        }
        vehicles.push((route.vehicle_type, route.vehicle));
        if let Some(route_cost) =
            checker.route(index, route, &mut clients, &mut pickups, &mut deliveries)
        {
            cost += route_cost;
            makespan = makespan.max(route.duration);
        }
    }
    for (client, count) in clients.iter().enumerate() {
        if *count > 1 {
            checker.report(
                None,
                K::Structure,
                format!("client {client} is visited {count} times"),
            );
        }
    }
    for shipment in 0..problem.shipments.len() {
        if pickups[shipment] != deliveries[shipment] {
            checker.report(
                None,
                K::Precedence,
                format!("shipment {shipment} is not picked up and delivered by one vehicle"),
            );
        }
    }
    let mut feasible = true;
    for (index, group) in problem.groups.iter().enumerate() {
        let served = group
            .clients
            .iter()
            .filter(|client| clients.get(**client).is_some_and(|count| *count > 0))
            .count();
        if served > 1 {
            checker.report(
                None,
                K::Group,
                format!("group {index} has {served} clients served"),
            );
        }
        if group.required && served == 0 {
            feasible = false;
        }
    }
    // Everything not served must be listed, and nothing else.
    let mut listed_clients = vec![false; problem.clients.len()];
    let mut listed_shipments = vec![false; problem.shipments.len()];
    for entry in &solution.unassigned {
        let slot = match entry.job {
            JobRef::Client(client) => listed_clients.get_mut(client),
            JobRef::Shipment(shipment) => listed_shipments.get_mut(shipment),
        };
        match slot {
            Some(slot) if !*slot => *slot = true,
            _ => checker.report(
                None,
                K::Unassigned,
                format!("bad unassigned entry {:?}", entry.job),
            ),
        }
    }
    for (client, details) in problem.clients.iter().enumerate() {
        let served = clients[client] > 0;
        if served == listed_clients[client] {
            checker.report(
                None,
                K::Unassigned,
                format!("client {client} is both or neither served and unassigned"),
            );
        }
        if !served {
            if details.group.is_none() && details.required {
                feasible = false;
            } else {
                cost += details.prize;
            }
        }
    }
    for (shipment, details) in problem.shipments.iter().enumerate() {
        let served = pickups[shipment].is_some();
        if served == listed_shipments[shipment] {
            checker.report(
                None,
                K::Unassigned,
                format!("shipment {shipment} is both or neither served and unassigned"),
            );
        }
        if !served {
            if details.required {
                feasible = false;
            } else {
                cost += details.prize;
            }
        }
    }
    if feasible != solution.feasible {
        checker.report(None, K::Unassigned, "feasibility flag is wrong".into());
    }
    cost += problem.objective.makespan_cost * makespan;
    if !close(cost, solution.cost) {
        checker.report(
            None,
            K::Accounting,
            format!("cost is {cost}, reported {}", solution.cost),
        );
    }
    checker.violations
}
