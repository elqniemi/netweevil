//! The scenario planner: documents of changes to a network, and what they
//! mean for the engines.
//!
//! - [`Part`], [`Scenario`] and [`Plan`] are the documents, with
//!   [`ChangeKind`] for the kinds of change.
//! - [`PlannerStore`] keeps their versions ([`store`]), [`bundle`] moves
//!   them between workspaces, [`base`] links them to a dataset.
//! - [`resolve_scenario`] and [`resolve_plan`] give flat lists of changes.
//! - [`StreetChanges`] and [`StreetState`] apply the street and the traffic
//!   share.
//! - [`DataChanges`] applies the demand and places share.
//! - [`TransitChanges`] applies the timetable, feeds and fares share.
//! - [`compare`] matches results by identity and calculates indicators.
//!
//! The crate does not know the API or the CLI. `docs/concepts/scenarios.md`
//! is the design.

pub mod base;
pub mod bundle;
pub mod charts;
pub mod compare;
pub mod convert;
mod data;
pub mod edits;
mod error;
mod junctions;
mod model;
mod params;
mod resolve;
pub mod simulation;
pub mod store;
mod street;
mod supply;
#[cfg(test)]
mod tests;
mod time;
mod transit;
pub mod weighted;

pub use data::{DataChanges, DataShare};
pub use error::{Engine, Result, ScenarioError};
pub use junctions::{
    JunctionControl, JunctionNode, JunctionSelector, SignalPhase, SignalPlan, SignalsChange,
    TransitPriority,
};
pub use model::*;
pub use resolve::{
    MadeOn, ResolvedChange, ResolvedPlan, ResolvedScenario, Source, resolve_plan, resolve_scenario,
};
pub use simulation::SimulationChange;
pub use store::{DocumentKind, FileStore, MemoryStore, PlannerStore, Reference};
pub use street::{
    AppliedChange, Conflict, StreetChange, StreetChanges, StreetContext, StreetState, TrafficState,
    key_hash, select,
};
pub use supply::*;
pub use transit::{NoTransit, TransitChanges, TransitLookup, TransitShare};
