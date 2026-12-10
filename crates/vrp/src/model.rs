//! Problem description: the request side of the solver.
//!
//! Every quantity is a plain `f64` in whatever unit the caller's matrices
//! use; NetWeevil passes seconds and metres. Times are offsets from an
//! arbitrary common origin (for example midnight). Locations are indices
//! into the profile matrices.

use serde::{Deserialize, Serialize};

/// A complete vehicle routing instance.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VrpProblem {
    /// Routing profiles; each vehicle type names one by index.
    pub profiles: Vec<Profile>,
    /// Depots that vehicles start from, end at and reload at.
    #[serde(default)]
    pub depots: Vec<Depot>,
    pub vehicle_types: Vec<VehicleType>,
    #[serde(default)]
    pub clients: Vec<Client>,
    /// Paired pickups and deliveries.
    #[serde(default)]
    pub shipments: Vec<Shipment>,
    /// Sets of alternative clients, of which at most one is visited.
    #[serde(default)]
    pub groups: Vec<ClientGroup>,
    #[serde(default)]
    pub objective: Objective,
}

/// A dense square matrix in row-major order.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Matrix {
    pub size: usize,
    /// `size * size` values; entry `from * size + to`. A non-finite or
    /// negative value marks a pair without a connection.
    pub values: Vec<f64>,
}

impl Matrix {
    pub fn new(size: usize, values: Vec<f64>) -> Self {
        Self { size, values }
    }

    /// Builds a matrix from a function of `(from, to)`.
    pub fn from_fn(size: usize, mut value: impl FnMut(usize, usize) -> f64) -> Self {
        let mut values = Vec::with_capacity(size * size);
        for from in 0..size {
            for to in 0..size {
                values.push(value(from, to));
            }
        }
        Self { size, values }
    }

    pub fn get(&self, from: usize, to: usize) -> f64 {
        self.values[from * self.size + to]
    }
}

/// Travel costs of one mode of transport over all locations.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    #[serde(default)]
    pub name: String,
    pub distances: Matrix,
    pub durations: Matrix,
    /// Time-dependent travel durations. A leg departing at time `t` uses
    /// the last slice whose `start` is at or before `t`; legs departing
    /// before the first slice use `durations` unchanged.
    #[serde(default)]
    pub time_slices: Vec<TimeSlice>,
}

/// Travel durations that apply from `start` until the next slice.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeSlice {
    pub start: f64,
    /// Multiplier on the profile's base durations. Ignored when
    /// `durations` is given. Default 1.
    #[serde(default)]
    pub duration_factor: Option<f64>,
    /// Full replacement duration matrix for this slice.
    #[serde(default)]
    pub durations: Option<Matrix>,
}

/// An interval in which service may start.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeWindow {
    #[serde(default)]
    pub earliest: f64,
    /// Unbounded when absent.
    #[serde(default)]
    pub latest: Option<f64>,
}

impl TimeWindow {
    pub fn new(earliest: f64, latest: f64) -> Self {
        Self {
            earliest,
            latest: Some(latest),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Depot {
    #[serde(default)]
    pub name: String,
    pub location: usize,
    /// Opening hours; vehicles leave, reload and return within them.
    #[serde(default)]
    pub time_window: Option<TimeWindow>,
    /// Time to load a vehicle at the start of each trip from this depot.
    #[serde(default)]
    pub service_duration: f64,
}

/// A single visit that delivers goods from the depot, returns goods to the
/// depot, or both.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Client {
    #[serde(default)]
    pub name: String,
    pub location: usize,
    /// Amounts brought from the depot, per load dimension.
    #[serde(default)]
    pub delivery: Vec<f64>,
    /// Amounts taken back to the depot, per load dimension.
    #[serde(default)]
    pub pickup: Vec<f64>,
    #[serde(default)]
    pub service_duration: f64,
    /// Service must start inside one of these windows. Empty means any
    /// time. Windows may be given in any order and must not overlap.
    #[serde(default)]
    pub time_windows: Vec<TimeWindow>,
    /// Earliest time a vehicle may leave the depot on the trip that visits
    /// this client.
    #[serde(default)]
    pub release_time: f64,
    /// Reward for visiting an optional client. It is charged as a cost
    /// when the client is left out.
    #[serde(default)]
    pub prize: f64,
    #[serde(default = "default_true")]
    pub required: bool,
    /// Index of the mutually exclusive group this client belongs to.
    #[serde(default)]
    pub group: Option<usize>,
    /// Skills a vehicle needs to serve this client.
    #[serde(default)]
    pub skills: Vec<String>,
    /// Vehicle types allowed to serve this client. Any type when absent.
    #[serde(default)]
    pub allowed_vehicle_types: Option<Vec<usize>>,
    /// Soft deadline: starting service later costs `lateness_cost` per
    /// time unit. Hard windows still apply.
    #[serde(default)]
    pub soft_latest: Option<f64>,
    #[serde(default)]
    pub lateness_cost: f64,
}

impl Default for Client {
    fn default() -> Self {
        Self {
            name: String::new(),
            location: 0,
            delivery: Vec::new(),
            pickup: Vec::new(),
            service_duration: 0.0,
            time_windows: Vec::new(),
            release_time: 0.0,
            prize: 0.0,
            required: true,
            group: None,
            skills: Vec::new(),
            allowed_vehicle_types: None,
            soft_latest: None,
            lateness_cost: 0.0,
        }
    }
}

/// One end of a shipment.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShipmentStop {
    pub location: usize,
    #[serde(default)]
    pub service_duration: f64,
    #[serde(default)]
    pub time_windows: Vec<TimeWindow>,
    #[serde(default)]
    pub soft_latest: Option<f64>,
    #[serde(default)]
    pub lateness_cost: f64,
}

/// Goods carried from a pickup stop to a delivery stop by one vehicle, the
/// pickup first.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shipment {
    #[serde(default)]
    pub name: String,
    pub pickup: ShipmentStop,
    pub delivery: ShipmentStop,
    /// Amounts on board between the two stops, per load dimension.
    #[serde(default)]
    pub amount: Vec<f64>,
    #[serde(default)]
    pub prize: f64,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub allowed_vehicle_types: Option<Vec<usize>>,
}

impl Default for Shipment {
    fn default() -> Self {
        Self {
            name: String::new(),
            pickup: ShipmentStop::default(),
            delivery: ShipmentStop::default(),
            amount: Vec::new(),
            prize: 0.0,
            required: true,
            skills: Vec::new(),
            allowed_vehicle_types: None,
        }
    }
}

/// Alternative clients. Exactly one is visited when the group is required
/// and at most one otherwise.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientGroup {
    #[serde(default)]
    pub name: String,
    pub clients: Vec<usize>,
    #[serde(default = "default_true")]
    pub required: bool,
}

/// A pause the driver takes between two stops.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Break {
    /// The break starts no earlier than this.
    pub earliest: f64,
    /// The break starts no later than this. A route that is still under
    /// way after this time must have taken the break.
    pub latest: f64,
    pub duration: f64,
}

/// A set of identical vehicles.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleType {
    #[serde(default)]
    pub name: String,
    /// Number of vehicles of this type.
    #[serde(default = "default_one")]
    pub count: usize,
    /// Capacity per load dimension. Missing dimensions are zero; an empty
    /// list is no limit in any dimension.
    #[serde(default)]
    pub capacity: Vec<f64>,
    /// Depot index the route starts at. `null` starts at the first stop.
    #[serde(default = "default_depot")]
    pub start_depot: Option<usize>,
    /// Depot index the route ends at. `null` ends at the last stop.
    #[serde(default = "default_depot")]
    pub end_depot: Option<usize>,
    /// Cost of using a vehicle at all.
    #[serde(default)]
    pub fixed_cost: f64,
    /// Shift bounds: the route starts no earlier than `earliest` and ends
    /// no later than `latest`.
    #[serde(default)]
    pub shift: Option<TimeWindow>,
    /// Latest time the route may start.
    #[serde(default)]
    pub latest_start: Option<f64>,
    /// Nominal route duration; time beyond it is overtime.
    #[serde(default)]
    pub shift_duration: Option<f64>,
    /// Overtime allowed beyond `shift_duration`.
    #[serde(default)]
    pub max_overtime: f64,
    #[serde(default)]
    pub unit_overtime_cost: f64,
    #[serde(default)]
    pub max_distance: Option<f64>,
    #[serde(default = "default_unit")]
    pub unit_distance_cost: f64,
    #[serde(default)]
    pub unit_duration_cost: f64,
    /// Index into `profiles`.
    #[serde(default)]
    pub profile: usize,
    /// Load on board from the start that is dropped at the first depot
    /// visit, per load dimension.
    #[serde(default)]
    pub initial_load: Vec<f64>,
    /// Depots the vehicle may visit mid-route to unload and reload.
    #[serde(default)]
    pub reload_depots: Vec<usize>,
    #[serde(default)]
    pub max_reloads: Option<usize>,
    #[serde(default)]
    pub skills: Vec<String>,
    /// Largest number of client and shipment stops on the route.
    #[serde(default)]
    pub max_stops: Option<usize>,
    #[serde(default)]
    pub breaks: Vec<Break>,
}

impl Default for VehicleType {
    fn default() -> Self {
        Self {
            name: String::new(),
            count: 1,
            capacity: Vec::new(),
            start_depot: Some(0),
            end_depot: Some(0),
            fixed_cost: 0.0,
            shift: None,
            latest_start: None,
            shift_duration: None,
            max_overtime: 0.0,
            unit_overtime_cost: 0.0,
            max_distance: None,
            unit_distance_cost: 1.0,
            unit_duration_cost: 0.0,
            profile: 0,
            initial_load: Vec::new(),
            reload_depots: Vec::new(),
            max_reloads: None,
            skills: Vec::new(),
            max_stops: None,
            breaks: Vec::new(),
        }
    }
}

/// Terms added to the sum of route costs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Objective {
    /// Cost per time unit of the longest route duration. A positive value
    /// balances routes and shortens the makespan.
    #[serde(default)]
    pub makespan_cost: f64,
}

/// A stop in a caller-supplied route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stop {
    /// Client index.
    Client(usize),
    /// Shipment index, pickup end.
    Pickup(usize),
    /// Shipment index, delivery end.
    Delivery(usize),
}

/// One route of a warm start.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InitialRoute {
    pub vehicle_type: usize,
    pub stops: Vec<Stop>,
}

/// Search controls. The search stops at the first limit reached; with no
/// limit at all it runs for a default iteration budget.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SolveOptions {
    #[serde(default)]
    pub seed: u64,
    /// Search threads (islands). Defaults to the available parallelism,
    /// at most 16.
    #[serde(default)]
    pub threads: Option<usize>,
    /// Wall-clock budget in seconds.
    #[serde(default)]
    pub time_limit_s: Option<f64>,
    /// Iterations per island.
    #[serde(default)]
    pub max_iterations: Option<u64>,
    /// Stops once no island has improved the best solution for this many
    /// iterations per island.
    #[serde(default)]
    pub max_iterations_without_improvement: Option<u64>,
    /// Size of the granular neighbourhood of each stop.
    #[serde(default = "default_neighbours")]
    pub neighbours: usize,
    /// Routes to start the search from. Stops that cannot be placed are
    /// inserted by the solver.
    #[serde(default)]
    pub initial_routes: Vec<InitialRoute>,
    /// Stops as soon as the best cost is at or below this value.
    #[serde(default)]
    pub target_cost: Option<f64>,
}

impl Default for SolveOptions {
    fn default() -> Self {
        Self {
            seed: 0,
            threads: None,
            time_limit_s: None,
            max_iterations: None,
            max_iterations_without_improvement: None,
            neighbours: default_neighbours(),
            initial_routes: Vec::new(),
            target_cost: None,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_one() -> usize {
    1
}

fn default_unit() -> f64 {
    1.0
}

fn default_depot() -> Option<usize> {
    Some(0)
}

fn default_neighbours() -> usize {
    25
}
