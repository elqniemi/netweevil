//! Vehicle routing optimisation over travel cost matrices.
//!
//! The crate is a pure solver: it knows nothing about road networks. A
//! [`VrpProblem`] names locations by matrix index and carries one or more
//! profiles, each a distance and a duration matrix. [`solve`] returns
//! routes with full timetables, and [`validate`] rechecks any solution
//! from scratch against the problem.
//!
//! The model covers capacitated routing with several load dimensions,
//! time windows (several per stop), service and release times, multiple
//! depots, heterogeneous fleets with shifts, overtime and distance
//! limits, simultaneous pickup and delivery, paired shipments, optional
//! clients with prizes, mutually exclusive client groups, reloading
//! mid-route, skills, stop limits, driver breaks, soft deadlines, open
//! routes, time-dependent travel and a makespan term.
//!
//! The search is ruin and recreate with a granular local search and
//! simulated annealing acceptance. Each thread runs its own search from
//! its own random stream; the threads meet at fixed iteration counts,
//! where a thread that has stopped improving continues from the best
//! solution found so far. Limits may be broken during the search at a
//! penalty that adapts to how often they are.
//!
//! Multi-trip routes have their own moves: a depot visit is added to an
//! overloaded route, dropped when it does not pay, slid along the route
//! (which hands the stops it passes to the neighbouring trip) or moved
//! to another depot, and whole trips move and swap between and within
//! routes.
//!
//! A run stopped by an iteration limit is a function of the request,
//! the seed and the thread count. A run stopped by the clock or by the
//! progress callback is not reproducible.
//!
//! All arithmetic is `f64`; cost differences below `1e-7` are treated as
//! ties. Matrix entries that are negative or not finite mean "no way
//! through".

pub mod io;
mod model;
mod problem;
mod rng;
mod search;
mod solution;
mod solver;
mod validate;

pub use model::{
    Break, Client, ClientGroup, Depot, InitialRoute, Matrix, Objective, Profile, Shipment,
    ShipmentStop, SolveOptions, Stop, TimeSlice, TimeWindow, VehicleType, VrpProblem,
};
pub use solution::{
    Activity, JobRef, Progress, RouteResult, SearchStats, StopReason, Summary, Unassigned,
    UnassignedReason, Visit, VrpSolution,
};
pub use solver::{solve, solve_with_progress};
pub use validate::{Violation, ViolationKind, validate};
