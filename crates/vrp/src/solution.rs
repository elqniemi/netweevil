//! Solver output: routes with timetables, what was left out and why, and
//! search statistics.

use serde::{Deserialize, Serialize};

/// What happens at one entry of a route's timetable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Activity {
    /// Departure; `depot` is absent on a route that starts at its first
    /// stop.
    Start {
        depot: Option<usize>,
    },
    Client {
        client: usize,
    },
    Pickup {
        shipment: usize,
    },
    Delivery {
        shipment: usize,
    },
    /// Mid-route depot visit that unloads and reloads the vehicle.
    Reload {
        depot: usize,
    },
    /// Driver break; `index` counts the vehicle type's breaks by start.
    Break {
        index: usize,
    },
    End {
        depot: Option<usize>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Visit {
    pub activity: Activity,
    /// Matrix location; absent for the ends of open routes. A break
    /// reports the location it is taken at.
    pub location: Option<usize>,
    pub arrival: f64,
    /// Start of service, after any waiting.
    pub start: f64,
    pub departure: f64,
    pub waiting: f64,
    /// Distance travelled so far.
    pub distance: f64,
    /// Load on board when leaving, per load dimension.
    pub load: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteResult {
    pub vehicle_type: usize,
    /// Index of the vehicle among those of its type.
    pub vehicle: usize,
    pub visits: Vec<Visit>,
    pub distance: f64,
    /// Time from departure to return, including waiting and breaks.
    pub duration: f64,
    pub start_time: f64,
    pub end_time: f64,
    pub waiting: f64,
    pub overtime: f64,
    /// Number of trips; more than one when the vehicle reloads.
    pub trips: usize,
    pub cost: f64,
}

/// A client or shipment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobRef {
    Client(usize),
    Shipment(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnassignedReason {
    /// No vehicle type has the skills or permission to serve it.
    NoCompatibleVehicle,
    /// Optional, and its prize does not cover the detour.
    NotProfitable,
    /// Another client of its group is served.
    GroupAlternative,
    /// No client of its required group could be served.
    GroupUnserved,
    /// Dropped because no solution within the limits was found. The
    /// limit named is the one its route broke.
    Capacity,
    Time,
    Distance,
    /// No way to or from its location. The solver sees such a job as one
    /// that breaks the distance limit; callers that built the matrices
    /// from a network set this reason.
    Unreachable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Unassigned {
    pub job: JobRef,
    pub reason: UnassignedReason,
}

/// Totals over all routes. `cost` of the solution is the sum of the cost
/// fields here.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub vehicles_used: usize,
    pub distance: f64,
    pub duration: f64,
    pub waiting: f64,
    pub overtime: f64,
    /// Longest route duration.
    pub makespan: f64,
    pub fixed_cost: f64,
    pub distance_cost: f64,
    pub duration_cost: f64,
    pub overtime_cost: f64,
    pub lateness_cost: f64,
    pub makespan_cost: f64,
    /// Prizes of optional clients and shipments left out.
    pub uncollected_prizes: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    TimeLimit,
    MaxIterations,
    NoImprovement,
    TargetCost,
    /// The progress callback asked to stop.
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchStats {
    /// Iterations summed over all threads.
    pub iterations: u64,
    pub elapsed_s: f64,
    /// When the returned solution was found.
    pub best_found_at_s: f64,
    /// Iteration of the finding thread at which it was found.
    pub best_found_at_iteration: u64,
    pub threads: usize,
    /// Synchronisation rounds between threads.
    pub rounds: u64,
    pub stop_reason: StopReason,
    /// Whether the same request reproduces this result exactly: true
    /// unless a wall-clock limit or the callback ended the search.
    pub deterministic: bool,
    /// Whether moves were verified by route simulation, which instances
    /// with multiple windows, soft deadlines, breaks, time-dependent
    /// travel or reloads require.
    pub simulated_moves: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VrpSolution {
    /// Whether every required client, shipment and group is served. The
    /// routes themselves always respect every constraint.
    pub feasible: bool,
    pub cost: f64,
    pub summary: Summary,
    /// Used vehicles only.
    pub routes: Vec<RouteResult>,
    pub unassigned: Vec<Unassigned>,
    pub stats: SearchStats,
}

/// Search state handed to a progress callback after each round.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    pub elapsed_s: f64,
    /// Iterations summed over all threads.
    pub iterations: u64,
    /// Cost of the best complete solution so far, if any.
    pub best_cost: Option<f64>,
    /// Whether the best cost improved in the last round.
    pub improved: bool,
}
