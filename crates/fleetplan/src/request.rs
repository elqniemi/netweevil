//! The user-level request: a fleet, jobs on the map and what to
//! minimize, instead of matrix indices.

use netweevil_query::{CostModel, DispatchVehicle};
use netweevil_vrp::SolveOptions;
use serde::{Deserialize, Serialize};

fn yes() -> bool {
    true
}

/// A vehicle routing problem stated on the network.
///
/// Times are seconds from a common origin of the caller's choice, for
/// example midnight. Amounts are in the caller's units, one number per
/// load dimension, in the same order everywhere.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VrpRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis_id: Option<String>,
    pub fleet: Fleet,
    /// Single visits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<Job>,
    /// Goods carried from a pickup to a delivery by one vehicle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shipments: Vec<ShipmentJob>,
    /// Jobs generated from stored H3 cell layers: one per cell with
    /// demand, at the cell's centre.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub job_layers: Vec<JobLayer>,
    #[serde(default)]
    pub objective: Objective,
    /// The instant that time 0 of the request stands for, as RFC 3339
    /// with a UTC offset. With loaded traffic, travel times are those of
    /// this instant's time-of-week bucket and of the live speeds valid
    /// then. Without it, or without traffic, they are the profile's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub departure_time: Option<String>,
    /// Further instants, as seconds after `departure_time`, from which
    /// the travel times of that moment's traffic apply to legs that
    /// depart then. Each costs one more matrix per profile. Needs
    /// `departure_time`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub traffic_slices_s: Vec<f64>,
    /// Largest distance from a point to its street network position; the
    /// query default when absent. Points farther away are unreachable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snap_max_distance_m: Option<f64>,
    /// Search controls: `time_limit_s`, `max_iterations`,
    /// `max_iterations_without_improvement`, `seed`, `threads`,
    /// `neighbours`, `target_cost`. `initial_routes` are in solver
    /// indices; use `initial_solution` for ids.
    #[serde(default)]
    pub options: SolveOptions,
    /// Routes to start the search from, as job ids per vehicle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initial_solution: Vec<InitialPlanRoute>,
    #[serde(default)]
    pub output: OutputOptions,
}

/// Vehicles, where they are based and what they can do. A fleet stands
/// alone as a JSON file: `analyze vrp --fleet` and `h3 dispatch --fleet`
/// read the same one.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fleet {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depots: Vec<DepotPoint>,
    pub vehicle_types: Vec<FleetVehicleType>,
    /// Vehicles at their own positions, in the shape of the dispatch
    /// request: `id`, `lon`, `lat` and `vehicle_type`. Each starts where
    /// it stands. A vehicle without a `vehicle_type` is of the first
    /// type.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vehicles: Vec<DispatchVehicle>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DepotPoint {
    pub id: String,
    pub lon: f64,
    pub lat: f64,
    /// Opening hours: vehicles leave, reload and return within them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_window: Option<Window>,
    /// Time to load a vehicle at the start of each trip.
    #[serde(default)]
    pub service_s: f64,
}

/// Service may start from `earliest_s` (the vehicle waits) and must
/// start by `latest_s`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    #[serde(default)]
    pub earliest_s: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_s: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BreakWindow {
    /// The break starts no earlier than this.
    pub earliest_s: f64,
    /// The break starts no later than this.
    pub latest_s: f64,
    pub duration_s: f64,
}

/// A class of vehicles. `type_id` is the name that `vehicles[].vehicle_type`
/// here and in dispatch requests, and `vehicle_types[].type_id` of a
/// simulation fleet, refer to.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetVehicleType {
    pub type_id: String,
    /// Vehicles of this type based at `depot`, besides the fleet's
    /// listed `vehicles` of this type. Defaults to 1 when the type has a
    /// depot and no listed vehicle, and to 0 otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    /// Street profile the type drives on; the default profile when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    /// Money rates, tolls and cost zones of the type. Its money is
    /// reported per stop and route, and is what the `money` and
    /// `generalized` objectives minimize. Routes between stops are the
    /// ones the model's own `optimize` picks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_model: Option<CostModel>,
    /// Depot the counted vehicles start from and return to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depot: Option<String>,
    /// Depot the vehicles end at instead of where they started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_depot: Option<String>,
    /// Routes end at their last stop.
    #[serde(default)]
    pub open_end: bool,
    /// Capacity per load dimension.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capacity: Vec<f64>,
    /// Cost of using a vehicle at all, in the unit of the objective.
    #[serde(default)]
    pub fixed_cost: f64,
    /// Cost per hour of route duration, waiting and service included,
    /// in the unit of the objective.
    #[serde(default)]
    pub cost_per_hour: f64,
    /// The route starts no earlier than `earliest_s` and ends no later
    /// than `latest_s`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shift: Option<Window>,
    /// Latest time the route may start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_start_s: Option<f64>,
    /// Longest route duration before overtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_duration_s: Option<f64>,
    /// Overtime allowed beyond `max_duration_s`.
    #[serde(default)]
    pub max_overtime_s: f64,
    /// Cost per hour of overtime, in the unit of the objective.
    #[serde(default)]
    pub overtime_cost_per_hour: f64,
    /// Longest route. Applies only when the objective minimizes
    /// `distance`: the solver limits the quantity it prices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_distance_m: Option<f64>,
    /// Most jobs and shipment stops on a route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_stops: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub breaks: Vec<BreakWindow>,
    /// Depots where a vehicle may unload and reload between trips.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reload_depots: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_reloads: Option<usize>,
    /// Load on board at the start, per load dimension.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initial_load: Vec<f64>,
}

impl FleetVehicleType {
    /// A type with only its id set.
    pub fn new(type_id: impl Into<String>) -> Self {
        Self {
            type_id: type_id.into(),
            count: None,
            profile_id: None,
            cost_model: None,
            depot: None,
            end_depot: None,
            open_end: false,
            capacity: Vec::new(),
            fixed_cost: 0.0,
            cost_per_hour: 0.0,
            shift: None,
            latest_start_s: None,
            max_duration_s: None,
            max_overtime_s: 0.0,
            overtime_cost_per_hour: 0.0,
            max_distance_m: None,
            max_stops: None,
            skills: Vec::new(),
            breaks: Vec::new(),
            reload_depots: Vec::new(),
            max_reloads: None,
            initial_load: Vec::new(),
        }
    }
}

/// A single visit that delivers goods from the depot, returns goods to
/// it, or both.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub id: String,
    pub lon: f64,
    pub lat: f64,
    /// Amounts brought from the depot, per load dimension.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivery: Vec<f64>,
    /// Amounts taken back to the depot, per load dimension.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pickup: Vec<f64>,
    #[serde(default)]
    pub service_s: f64,
    /// Service starts inside one of these windows; any time when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub time_windows: Vec<Window>,
    /// Earliest time a vehicle may leave the depot on the trip that
    /// serves the job.
    #[serde(default)]
    pub release_s: f64,
    /// An optional job is served when that costs less than its `prize`.
    #[serde(default = "yes")]
    pub required: bool,
    /// Reward for serving an optional job, in the unit of the objective.
    #[serde(default)]
    pub prize: f64,
    /// Jobs with the same group are alternatives: one of them is served.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Skills a vehicle needs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// Vehicle types allowed to serve the job; any type when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vehicle_types: Option<Vec<String>>,
    /// Soft deadline: starting service later costs `lateness_cost` per
    /// second, in the unit of the objective.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_latest_s: Option<f64>,
    #[serde(default)]
    pub lateness_cost: f64,
}

impl Job {
    /// A required job at a position, with nothing else set.
    pub fn at(id: impl Into<String>, lon: f64, lat: f64) -> Self {
        Self {
            id: id.into(),
            lon,
            lat,
            delivery: Vec::new(),
            pickup: Vec::new(),
            service_s: 0.0,
            time_windows: Vec::new(),
            release_s: 0.0,
            required: true,
            prize: 0.0,
            group: None,
            skills: Vec::new(),
            vehicle_types: None,
            soft_latest_s: None,
            lateness_cost: 0.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShipmentEnd {
    pub lon: f64,
    pub lat: f64,
    #[serde(default)]
    pub service_s: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub time_windows: Vec<Window>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShipmentJob {
    pub id: String,
    pub pickup: ShipmentEnd,
    pub delivery: ShipmentEnd,
    /// Amounts on board between the two stops, per load dimension.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub amount: Vec<f64>,
    #[serde(default = "yes")]
    pub required: bool,
    #[serde(default)]
    pub prize: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vehicle_types: Option<Vec<String>>,
}

/// Jobs from the cells of a stored H3 layer: one job per cell with a
/// positive value in `column`, at the cell's centre, with id
/// `<id_prefix><cell>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobLayer {
    pub layer_id: String,
    /// Column holding the amount to deliver to the cell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    /// Column holding the amount to pick up in the cell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pickup_column: Option<String>,
    /// Load dimension the amounts count in.
    #[serde(default)]
    pub dimension: usize,
    /// A cell with more than this becomes several jobs of at most this
    /// amount each, with ids `<cell>#<n>`. Set it at or below the vehicle
    /// capacity so that no cell is too large to serve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_amount: Option<f64>,
    /// Service time of each job.
    #[serde(default)]
    pub service_s: f64,
    /// Further service time per unit of amount.
    #[serde(default)]
    pub service_s_per_unit: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub time_windows: Vec<Window>,
    #[serde(default = "yes")]
    pub required: bool,
    /// Prize of each optional job per unit of amount.
    #[serde(default)]
    pub prize_per_unit: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id_prefix: String,
}

/// What a leg costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Minimize {
    /// Travel time in seconds.
    #[default]
    Time,
    /// Distance in metres.
    Distance,
    /// Money of the vehicle type's cost model.
    Money,
    /// Travel time plus money at the value of time, in seconds.
    Generalized,
    /// What the route between two stops minimizes: the profile's
    /// generalized cost, or the objective of the cost model.
    Cost,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Objective {
    #[serde(default)]
    pub minimize: Minimize,
    /// Money one hour is worth, for `generalized`; the cost model's own
    /// value when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_of_time_per_hour: Option<f64>,
    /// Cost per second of the longest route duration, in the unit of
    /// the objective. A positive value balances the routes.
    #[serde(default)]
    pub makespan_cost: f64,
}

/// A route of a warm start.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InitialPlanRoute {
    /// Vehicle id or vehicle type id.
    pub vehicle: String,
    /// Job ids in visit order. A shipment id appears twice: its pickup,
    /// then its delivery.
    pub stops: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputOptions {
    /// Route every leg again for its path and give each route a
    /// `geometry` of `[lon, lat]` positions.
    #[serde(default)]
    pub geometry: bool,
    /// Largest number of route legs that `geometry` routes; beyond it
    /// the geometry is left out with a warning.
    #[serde(default = "default_geometry_legs")]
    pub max_geometry_legs: usize,
}

fn default_geometry_legs() -> usize {
    20_000
}

impl Default for OutputOptions {
    fn default() -> Self {
        Self {
            geometry: false,
            max_geometry_legs: default_geometry_legs(),
        }
    }
}

impl VrpRequest {
    /// The cost models of the request, for hosts that resolve the stored
    /// layers their zones name.
    pub fn cost_models_mut(&mut self) -> impl Iterator<Item = &mut CostModel> {
        self.fleet
            .vehicle_types
            .iter_mut()
            .filter_map(|vehicle| vehicle.cost_model.as_mut())
    }
}
