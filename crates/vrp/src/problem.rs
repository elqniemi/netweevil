//! The compiled instance the search runs on.
//!
//! Stops and depots become nodes of one index space with flat matrices per
//! profile: activities (client visits, shipment pickups and deliveries)
//! first, then one terminal per depot and a final terminal with zero-cost
//! legs that open routes start from or end at.

use anyhow::{Result, bail, ensure};
use rustc_hash::FxHashMap;

use crate::model::{Break, Stop, TimeWindow, VrpProblem};
use crate::search::segment::{LoadSeg, TimeSeg};

mod matrices;
mod neighbours;

/// Most load dimensions, including the hidden stop counter.
pub(crate) const MAX_DIMS: usize = 8;
/// Stand-in for a leg without a connection.
pub(crate) const UNREACHABLE: f64 = 1e9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Client,
    Pickup,
    Delivery,
}

#[derive(Debug)]
pub(crate) struct SliceData {
    pub start: f64,
    pub dur: Vec<f64>,
}

#[derive(Debug)]
pub(crate) struct ProfileData {
    pub dist: Vec<f64>,
    /// Durations, or their elementwise minimum over all time slices.
    pub dur: Vec<f64>,
    /// Base durations when the profile is time-dependent.
    pub base_dur: Vec<f64>,
    pub slices: Vec<SliceData>,
}

#[derive(Debug, Clone)]
pub(crate) struct Job {
    pub first: u32,
    pub acts: u32,
    pub required: bool,
    pub prize: f64,
    pub group: Option<u32>,
    pub mask: u64,
    /// Whether any vehicle type can serve the job.
    pub assignable: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Group {
    pub jobs: Vec<u32>,
    pub required: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Terminal {
    pub early: f64,
    pub late: f64,
    pub service: f64,
}

#[derive(Debug, Clone)]
pub(crate) struct VType {
    pub profile: usize,
    pub count: usize,
    pub capacity: [f64; MAX_DIMS],
    pub initial: [f64; MAX_DIMS],
    pub start: u32,
    pub end: u32,
    pub fixed: f64,
    pub unit_dist: f64,
    pub unit_dur: f64,
    pub unit_over: f64,
    pub shift_dur: f64,
    pub max_over: f64,
    pub max_dist: f64,
    pub mask: u64,
    pub start_seg: TimeSeg,
    pub end_seg: TimeSeg,
    /// Types with equal classes can share cached route suffixes.
    pub tail_class: u32,
    pub reloads: Vec<u32>,
    pub max_reloads: usize,
    pub breaks: Vec<Break>,
}

#[derive(Debug)]
pub(crate) struct Problem {
    pub n_act: usize,
    pub n_nodes: usize,
    pub n_depots: usize,
    /// Load dimensions including the hidden stop counter.
    pub dims: usize,
    /// Load dimensions of the request.
    pub user_dims: usize,
    pub stops_dim: Option<usize>,
    pub profiles: Vec<ProfileData>,
    pub kind: Vec<Kind>,
    pub act_job: Vec<u32>,
    pub act_mask: Vec<u64>,
    /// Singleton schedule segment per node; terminals as reload visits.
    pub single_t: Vec<TimeSeg>,
    /// Singleton load segments, `n_nodes * dims`.
    pub single_l: Vec<LoadSeg>,
    pub service: Vec<f64>,
    pub release: Vec<f64>,
    /// Sorted windows per activity.
    pub windows: Vec<Vec<(f64, f64)>>,
    pub soft_latest: Vec<f64>,
    pub lateness_cost: Vec<f64>,
    pub terminals: Vec<Terminal>,
    /// Matrix location of each node; `None` for the open-route terminal.
    pub node_location: Vec<Option<usize>>,
    pub jobs: Vec<Job>,
    pub n_clients: usize,
    pub groups: Vec<Group>,
    pub vtypes: Vec<VType>,
    /// Vehicle type of every vehicle, grouped by type.
    pub vehicles: Vec<u32>,
    pub neighbours: Vec<u32>,
    pub k: usize,
    pub has_time: bool,
    pub simple_loads: bool,
    pub has_load: bool,
    pub exact: bool,
    pub symmetric: bool,
    pub has_skills: bool,
    pub has_shipments: bool,
    pub has_reloads: bool,
    pub makespan_cost: f64,
    /// Rough cost of one typical leg, for scaling penalties.
    pub avg_leg_cost: f64,
    /// Travel cost per unit of travel time and per unit of distance,
    /// which put penalties for lateness and excess distance on the
    /// scale of the objective.
    pub time_value: f64,
    pub dist_value: f64,
    pub avg_demand: [f64; MAX_DIMS],
}

impl Problem {
    #[inline]
    pub(crate) fn is_act(&self, node: u32) -> bool {
        (node as usize) < self.n_act
    }

    #[inline]
    pub(crate) fn neighbours_of(&self, act: u32) -> &[u32] {
        let start = act as usize * self.k;
        &self.neighbours[start..start + self.k]
    }

    #[inline]
    pub(crate) fn load_single(&self, node: u32) -> &[LoadSeg] {
        let start = node as usize * self.dims;
        &self.single_l[start..start + self.dims]
    }

    pub(crate) fn depot_of(&self, node: u32) -> Option<usize> {
        let index = node as usize - self.n_act;
        (index < self.n_depots).then_some(index)
    }

    /// Request-side name of an activity.
    pub(crate) fn stop_of(&self, act: u32) -> Stop {
        let job = self.act_job[act as usize] as usize;
        match self.kind[act as usize] {
            Kind::Client => Stop::Client(job),
            Kind::Pickup => Stop::Pickup(job - self.n_clients),
            Kind::Delivery => Stop::Delivery(job - self.n_clients),
        }
    }

    pub(crate) fn act_of(&self, stop: Stop) -> Option<u32> {
        let n_shipments = self.jobs.len() - self.n_clients;
        match stop {
            Stop::Client(index) if index < self.n_clients => Some(index as u32),
            Stop::Pickup(index) if index < n_shipments => Some((self.n_clients + 2 * index) as u32),
            Stop::Delivery(index) if index < n_shipments => {
                Some((self.n_clients + 2 * index + 1) as u32)
            }
            _ => None,
        }
    }

    /// Travel duration of a leg departing at `time`.
    #[inline]
    pub(crate) fn travel(&self, profile: usize, from: u32, to: u32, time: f64) -> f64 {
        let data = &self.profiles[profile];
        let index = from as usize * self.n_nodes + to as usize;
        if data.slices.is_empty() {
            return data.dur[index];
        }
        let mut value = data.base_dur[index];
        for slice in &data.slices {
            if slice.start <= time {
                value = slice.dur[index];
            } else {
                break;
            }
        }
        value
    }

    pub(crate) fn compile(request: &VrpProblem, neighbours: usize) -> Result<Self> {
        compile(request, neighbours)
    }
}

fn finite_non_negative(value: f64, what: &str) -> Result<f64> {
    ensure!(
        value.is_finite() && value >= 0.0,
        "{what} must be finite and non-negative, got {value}"
    );
    Ok(value)
}

fn normalise_windows(windows: &[TimeWindow], what: &str) -> Result<Vec<(f64, f64)>> {
    let mut result = Vec::with_capacity(windows.len().max(1));
    for window in windows {
        let latest = window.latest.unwrap_or(f64::INFINITY);
        ensure!(
            window.earliest.is_finite() && !latest.is_nan() && window.earliest <= latest,
            "{what}: time window [{}, {latest}] is empty or not finite",
            window.earliest
        );
        result.push((window.earliest, latest));
    }
    if result.is_empty() {
        result.push((0.0, f64::INFINITY));
    }
    result.sort_by(|a, b| a.0.total_cmp(&b.0));
    for pair in result.windows(2) {
        ensure!(pair[0].1 < pair[1].0, "{what}: time windows overlap");
    }
    Ok(result)
}

struct SkillTable {
    bits: FxHashMap<String, u32>,
    allowed_sets: FxHashMap<Vec<usize>, u32>,
    next: u32,
}

impl SkillTable {
    fn bit(&mut self) -> Result<u32> {
        ensure!(
            self.next < 64,
            "at most 64 distinct skills and vehicle restrictions are supported"
        );
        self.next += 1;
        Ok(self.next - 1)
    }

    fn skill(&mut self, name: &str) -> Result<u64> {
        if let Some(bit) = self.bits.get(name) {
            return Ok(1 << bit);
        }
        let bit = self.bit()?;
        self.bits.insert(name.to_owned(), bit);
        Ok(1 << bit)
    }

    fn job_mask(
        &mut self,
        skills: &[String],
        allowed: Option<&Vec<usize>>,
        n_types: usize,
        what: &str,
    ) -> Result<u64> {
        let mut mask = 0;
        for skill in skills {
            mask |= self.skill(skill)?;
        }
        if let Some(allowed) = allowed {
            let mut set = allowed.clone();
            set.sort_unstable();
            set.dedup();
            if let Some(bad) = set.iter().find(|index| **index >= n_types) {
                bail!("{what}: allowed vehicle type {bad} does not exist");
            }
            let bit = match self.allowed_sets.get(&set) {
                Some(bit) => *bit,
                None => {
                    let bit = self.bit()?;
                    self.allowed_sets.insert(set, bit);
                    bit
                }
            };
            mask |= 1 << bit;
        }
        Ok(mask)
    }
}

fn pad(values: &[f64], what: &str) -> Result<[f64; MAX_DIMS]> {
    let mut result = [0.0; MAX_DIMS];
    for (slot, value) in result.iter_mut().zip(values) {
        *slot = finite_non_negative(*value, what)?;
    }
    Ok(result)
}

fn compile(request: &VrpProblem, neighbours: usize) -> Result<Problem> {
    ensure!(
        !request.profiles.is_empty(),
        "at least one profile is required"
    );
    ensure!(
        !request.vehicle_types.is_empty(),
        "at least one vehicle type is required"
    );
    let n_locations = request.profiles[0].distances.size;
    for (index, profile) in request.profiles.iter().enumerate() {
        for (matrix, name) in [
            (&profile.distances, "distances"),
            (&profile.durations, "durations"),
        ] {
            ensure!(
                matrix.size == n_locations && matrix.values.len() == n_locations * n_locations,
                "profile {index}: {name} must be {n_locations} x {n_locations}"
            );
        }
        for slice in &profile.time_slices {
            ensure!(
                slice.start.is_finite(),
                "profile {index}: slice start must be finite"
            );
            if let Some(matrix) = &slice.durations {
                ensure!(
                    matrix.size == n_locations && matrix.values.len() == n_locations * n_locations,
                    "profile {index}: slice durations must be {n_locations} x {n_locations}"
                );
            }
            if let Some(factor) = slice.duration_factor {
                ensure!(
                    factor.is_finite() && factor > 0.0,
                    "profile {index}: slice duration factor must be positive"
                );
            }
        }
    }
    let check_location = |location: usize, what: &str| -> Result<()> {
        ensure!(
            location < n_locations,
            "{what}: location {location} is outside the {n_locations} x {n_locations} matrices"
        );
        Ok(())
    };

    let n_clients = request.clients.len();
    let n_shipments = request.shipments.len();
    let n_act = n_clients + 2 * n_shipments;
    let n_depots = request.depots.len();
    let n_nodes = n_act + n_depots + 1;
    let n_types = request.vehicle_types.len();

    let user_dims = request
        .clients
        .iter()
        .map(|client| client.delivery.len().max(client.pickup.len()))
        .chain(
            request
                .shipments
                .iter()
                .map(|shipment| shipment.amount.len()),
        )
        .chain(
            request
                .vehicle_types
                .iter()
                .map(|vehicle| vehicle.capacity.len().max(vehicle.initial_load.len())),
        )
        .max()
        .unwrap_or(0);
    let limits_stops = request
        .vehicle_types
        .iter()
        .any(|vehicle| vehicle.max_stops.is_some());
    let dims = user_dims + usize::from(limits_stops);
    ensure!(
        dims <= MAX_DIMS,
        "at most {} load dimensions are supported",
        MAX_DIMS - usize::from(limits_stops)
    );
    let stops_dim = limits_stops.then_some(user_dims);

    let mut skills = SkillTable {
        bits: FxHashMap::default(),
        allowed_sets: FxHashMap::default(),
        next: 0,
    };

    // Activities.
    let mut node_location: Vec<Option<usize>> = Vec::with_capacity(n_nodes);
    let mut kind = Vec::with_capacity(n_act);
    let mut act_job = Vec::with_capacity(n_act);
    let mut act_mask = Vec::with_capacity(n_act);
    let mut single_t = Vec::with_capacity(n_nodes);
    let mut single_l = vec![LoadSeg::default(); n_nodes * dims.max(1)];
    let mut service = Vec::with_capacity(n_nodes);
    let mut release = Vec::with_capacity(n_act);
    let mut windows = Vec::with_capacity(n_act);
    let mut soft_latest = Vec::with_capacity(n_act);
    let mut lateness_cost = Vec::with_capacity(n_act);
    let mut jobs = Vec::with_capacity(n_clients + n_shipments);
    let dims_alloc = dims.max(1);
    let mut simple_loads = true;
    let mut has_load = limits_stops;
    let mut exact = false;
    let mut has_time = request.objective.makespan_cost > 0.0;

    let mut push_act = |what: &str,
                        location: usize,
                        service_duration: f64,
                        tws: &[TimeWindow],
                        release_time: f64,
                        soft: Option<f64>,
                        late_cost: f64,
                        exact: &mut bool,
                        has_time: &mut bool|
     -> Result<()> {
        check_location(location, what)?;
        let service_duration = finite_non_negative(service_duration, what)?;
        let release_time = finite_non_negative(release_time, what)?;
        let late_cost = finite_non_negative(late_cost, what)?;
        let normalised = normalise_windows(tws, what)?;
        let early = normalised[0].0;
        let late = normalised[normalised.len() - 1].1;
        if normalised.len() > 1 {
            *exact = true;
        }
        let soft = match soft {
            Some(value) if late_cost > 0.0 => {
                ensure!(value.is_finite(), "{what}: soft deadline must be finite");
                *exact = true;
                value
            }
            _ => f64::INFINITY,
        };
        if early > 0.0 || late.is_finite() || release_time > 0.0 || soft.is_finite() {
            *has_time = true;
        }
        node_location.push(Some(location));
        single_t.push(TimeSeg::single(service_duration, early, late, release_time));
        service.push(service_duration);
        release.push(release_time);
        windows.push(normalised);
        soft_latest.push(soft);
        lateness_cost.push(late_cost);
        Ok(())
    };

    for (index, client) in request.clients.iter().enumerate() {
        let what = format!("client {index}");
        push_act(
            &what,
            client.location,
            client.service_duration,
            &client.time_windows,
            client.release_time,
            client.soft_latest,
            client.lateness_cost,
            &mut exact,
            &mut has_time,
        )?;
        let delivery = pad(&client.delivery, &what)?;
        let pickup = pad(&client.pickup, &what)?;
        for dim in 0..user_dims {
            single_l[index * dims_alloc + dim] = LoadSeg {
                d: delivery[dim],
                s: pickup[dim] - delivery[dim],
                m: (pickup[dim] - delivery[dim]).max(0.0),
            };
            if pickup[dim] > 0.0 {
                simple_loads = false;
            }
            if pickup[dim] > 0.0 || delivery[dim] > 0.0 {
                has_load = true;
            }
        }
        let mask = skills.job_mask(
            &client.skills,
            client.allowed_vehicle_types.as_ref(),
            n_types,
            &what,
        )?;
        if let Some(group) = client.group {
            ensure!(
                group < request.groups.len(),
                "{what}: group {group} does not exist"
            );
        }
        kind.push(Kind::Client);
        act_job.push(index as u32);
        act_mask.push(mask);
        jobs.push(Job {
            first: index as u32,
            acts: 1,
            required: client.required && client.group.is_none(),
            prize: finite_non_negative(client.prize, &what)?,
            group: client.group.map(|group| group as u32),
            mask,
            assignable: true,
        });
    }
    for (index, shipment) in request.shipments.iter().enumerate() {
        let what = format!("shipment {index}");
        let amount = pad(&shipment.amount, &what)?;
        let mask = skills.job_mask(
            &shipment.skills,
            shipment.allowed_vehicle_types.as_ref(),
            n_types,
            &what,
        )?;
        let first = n_clients + 2 * index;
        for (offset, stop) in [&shipment.pickup, &shipment.delivery]
            .into_iter()
            .enumerate()
        {
            push_act(
                &what,
                stop.location,
                stop.service_duration,
                &stop.time_windows,
                0.0,
                stop.soft_latest,
                stop.lateness_cost,
                &mut exact,
                &mut has_time,
            )?;
            for dim in 0..user_dims {
                single_l[(first + offset) * dims_alloc + dim] = if offset == 0 {
                    LoadSeg {
                        d: 0.0,
                        s: amount[dim],
                        m: amount[dim],
                    }
                } else {
                    LoadSeg {
                        d: 0.0,
                        s: -amount[dim],
                        m: 0.0,
                    }
                };
                if amount[dim] > 0.0 {
                    has_load = true;
                }
            }
            kind.push(if offset == 0 {
                Kind::Pickup
            } else {
                Kind::Delivery
            });
            act_job.push((n_clients + index) as u32);
            act_mask.push(mask);
        }
        simple_loads = false;
        jobs.push(Job {
            first: first as u32,
            acts: 2,
            required: shipment.required,
            prize: finite_non_negative(shipment.prize, &what)?,
            group: None,
            mask,
            assignable: true,
        });
    }
    if let Some(dim) = stops_dim {
        for act in 0..n_act {
            single_l[act * dims_alloc + dim] = LoadSeg {
                d: 1.0,
                s: -1.0,
                m: 0.0,
            };
        }
    }

    // Groups.
    let mut groups = Vec::with_capacity(request.groups.len());
    for (index, group) in request.groups.iter().enumerate() {
        ensure!(!group.clients.is_empty(), "group {index} has no clients");
        let mut members = Vec::with_capacity(group.clients.len());
        for client in &group.clients {
            ensure!(
                *client < n_clients,
                "group {index}: client {client} does not exist"
            );
            ensure!(
                request.clients[*client].group == Some(index),
                "group {index}: client {client} does not name this group"
            );
            ensure!(
                !members.contains(&(*client as u32)),
                "group {index}: client {client} is listed twice"
            );
            members.push(*client as u32);
        }
        groups.push(Group {
            jobs: members,
            required: group.required,
        });
    }
    for (index, client) in request.clients.iter().enumerate() {
        if let Some(group) = client.group {
            ensure!(
                request.groups[group].clients.contains(&index),
                "client {index} names group {group}, which does not list it"
            );
        }
    }

    // Terminals.
    let mut terminals = Vec::with_capacity(n_depots + 1);
    for (index, depot) in request.depots.iter().enumerate() {
        let what = format!("depot {index}");
        check_location(depot.location, &what)?;
        let window = normalise_windows(depot.time_window.as_slice(), &what)?[0];
        let service_duration = finite_non_negative(depot.service_duration, &what)?;
        if window.0 > 0.0 || window.1.is_finite() || service_duration > 0.0 {
            has_time = true;
        }
        node_location.push(Some(depot.location));
        single_t.push(TimeSeg::single(service_duration, window.0, window.1, 0.0));
        service.push(service_duration);
        terminals.push(Terminal {
            early: window.0,
            late: window.1,
            service: service_duration,
        });
    }
    node_location.push(None);
    single_t.push(TimeSeg::EMPTY);
    service.push(0.0);
    terminals.push(Terminal {
        early: 0.0,
        late: f64::INFINITY,
        service: 0.0,
    });

    let (profiles, symmetric, sliced) =
        matrices::expand_profiles(request, &node_location, n_locations);
    if sliced {
        exact = true;
        has_time = true;
    }

    // Vehicle types.
    let null_terminal = (n_nodes - 1) as u32;
    let mut vtypes: Vec<VType> = Vec::with_capacity(n_types);
    let mut vehicles = Vec::new();
    let mut tail_classes: Vec<(usize, u32, [u64; 3])> = Vec::new();
    let mut has_reloads = false;
    for (index, vehicle) in request.vehicle_types.iter().enumerate() {
        let what = format!("vehicle type {index}");
        ensure!(
            vehicle.profile < request.profiles.len(),
            "{what}: profile {} does not exist",
            vehicle.profile
        );
        let terminal = |depot: Option<usize>| -> Result<u32> {
            match depot {
                Some(depot) => {
                    ensure!(depot < n_depots, "{what}: depot {depot} does not exist");
                    Ok((n_act + depot) as u32)
                }
                None => Ok(null_terminal),
            }
        };
        let start = terminal(vehicle.start_depot)?;
        let end = terminal(vehicle.end_depot)?;
        let mut capacity = pad(&vehicle.capacity, &what)?;
        // A vehicle type without a capacity has no load limit.
        if vehicle.capacity.is_empty() {
            capacity[..user_dims].fill(f64::INFINITY);
        }
        let initial = pad(&vehicle.initial_load, &what)?;
        if let Some(dim) = stops_dim {
            capacity[dim] = vehicle
                .max_stops
                .map_or(f64::INFINITY, |stops| stops as f64);
        }
        let shift = normalise_windows(vehicle.shift.as_slice(), &what)?[0];
        let latest_start = vehicle.latest_start.unwrap_or(f64::INFINITY).min(shift.1);
        ensure!(
            latest_start >= shift.0,
            "{what}: latest start is before the shift starts"
        );
        let shift_dur = match vehicle.shift_duration {
            Some(value) => finite_non_negative(value, &what)?,
            None => f64::INFINITY,
        };
        let max_dist = match vehicle.max_distance {
            Some(value) => finite_non_negative(value, &what)?,
            None => f64::INFINITY,
        };
        let unit_dist = finite_non_negative(vehicle.unit_distance_cost, &what)?;
        let unit_dur = finite_non_negative(vehicle.unit_duration_cost, &what)?;
        let unit_over = finite_non_negative(vehicle.unit_overtime_cost, &what)?;
        let max_over = finite_non_negative(vehicle.max_overtime, &what)?;
        ensure!(
            vehicle.fixed_cost.is_finite(),
            "{what}: fixed cost must be finite"
        );
        if shift.0 > 0.0
            || shift.1.is_finite()
            || latest_start.is_finite()
            || shift_dur.is_finite()
            || unit_dur > 0.0
            || !vehicle.breaks.is_empty()
        {
            has_time = true;
        }
        let mut mask = 0;
        for skill in &vehicle.skills {
            mask |= skills.skill(skill)?;
        }
        let mut breaks = vehicle.breaks.clone();
        for item in &breaks {
            ensure!(
                item.earliest.is_finite()
                    && item.latest.is_finite()
                    && item.earliest <= item.latest
                    && item.duration.is_finite()
                    && item.duration >= 0.0,
                "{what}: break window is empty or not finite"
            );
        }
        breaks.sort_by(|a, b| a.earliest.total_cmp(&b.earliest));
        if !breaks.is_empty() {
            exact = true;
        }
        let mut reloads = Vec::with_capacity(vehicle.reload_depots.len());
        for depot in &vehicle.reload_depots {
            ensure!(
                *depot < n_depots,
                "{what}: reload depot {depot} does not exist"
            );
            reloads.push((n_act + depot) as u32);
        }
        let max_reloads = vehicle.max_reloads.unwrap_or(usize::MAX);
        if !reloads.is_empty() && max_reloads > 0 {
            has_reloads = true;
            exact = true;
        } else {
            reloads.clear();
        }
        let start_terminal = &terminals[start as usize - n_act];
        let end_terminal = &terminals[end as usize - n_act];
        let start_seg = TimeSeg::single(
            start_terminal.service,
            start_terminal.early.max(shift.0),
            start_terminal.late.min(latest_start),
            0.0,
        );
        let end_seg = TimeSeg::single(
            0.0,
            end_terminal.early.max(shift.0),
            end_terminal.late.min(shift.1),
            0.0,
        );
        let class_of = |classes: &mut Vec<(usize, u32, [u64; 3])>, node: u32, seg: &TimeSeg| {
            let key = (
                vehicle.profile,
                node,
                [seg.dur.to_bits(), seg.early.to_bits(), seg.late.to_bits()],
            );
            match classes.iter().position(|class| *class == key) {
                Some(position) => position as u32,
                None => {
                    classes.push(key);
                    (classes.len() - 1) as u32
                }
            }
        };
        let tail_class = class_of(&mut tail_classes, end, &end_seg);
        ensure!(vehicle.count <= 1_000_000, "{what}: too many vehicles");
        vehicles.extend(std::iter::repeat_n(index as u32, vehicle.count));
        vtypes.push(VType {
            profile: vehicle.profile,
            count: vehicle.count,
            capacity,
            initial,
            start,
            end,
            fixed: vehicle.fixed_cost,
            unit_dist,
            unit_dur,
            unit_over,
            shift_dur,
            max_over,
            max_dist,
            mask,
            start_seg,
            end_seg,
            tail_class,
            reloads,
            max_reloads,
            breaks,
        });
    }
    // Skills registered by jobs only: fill vehicle masks for the pseudo
    // skills that stand for allowed vehicle type sets.
    for (set, bit) in &skills.allowed_sets {
        for index in set {
            vtypes[*index].mask |= 1 << bit;
        }
    }
    let has_skills = skills.next > 0;
    for job in &mut jobs {
        job.assignable = vtypes
            .iter()
            .any(|vehicle| vehicle.count > 0 && job.mask & !vehicle.mask == 0);
    }
    if vtypes
        .iter()
        .any(|vehicle| vehicle.initial.iter().any(|load| *load > 0.0))
    {
        has_load = true;
    }

    // Scales for penalties.
    let mut avg_demand = [0.0; MAX_DIMS];
    for (dim, slot) in avg_demand.iter_mut().enumerate().take(dims) {
        let total: f64 = (0..n_act)
            .map(|act| {
                let seg = single_l[act * dims_alloc + dim];
                seg.d.max(seg.s.abs())
            })
            .sum();
        *slot = (total / n_act.max(1) as f64).max(1e-9);
    }

    let mut problem = Problem {
        n_act,
        n_nodes,
        n_depots,
        dims,
        user_dims,
        stops_dim,
        profiles,
        kind,
        act_job,
        act_mask,
        single_t,
        single_l,
        service,
        release,
        windows,
        soft_latest,
        lateness_cost,
        terminals,
        node_location,
        jobs,
        n_clients,
        groups,
        vtypes,
        vehicles,
        neighbours: Vec::new(),
        k: 0,
        has_time,
        simple_loads,
        has_load,
        exact,
        symmetric,
        has_skills,
        has_shipments: n_shipments > 0,
        has_reloads,
        makespan_cost: finite_non_negative(request.objective.makespan_cost, "makespan cost")?,
        avg_leg_cost: 1.0,
        time_value: 1.0,
        dist_value: 1.0,
        avg_demand,
    };
    neighbours::compute_neighbours(&mut problem, neighbours);
    Ok(problem)
}
