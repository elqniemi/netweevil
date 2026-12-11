//! Changes of street geometry: `network_edit` changes and the edit logs
//! that keep them with their history.
//!
//! - [`ops`] are the operations as documents hold them.
//! - `draft` is the network while operations change it, `evaluate` runs
//!   them on it, and `apply` carries the attributes into the patch.

mod apply;
mod draft;
mod evaluate;
pub mod ops;
mod osm_export;

pub(crate) use apply::{Edited, Progress, edited};
pub use evaluate::{OperationReport, Snapped};
pub use ops::Operation;
pub use osm_export::OsmExport;

#[cfg(test)]
mod tests;
