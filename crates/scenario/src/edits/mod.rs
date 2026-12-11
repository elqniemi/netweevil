//! Changes of street geometry: `network_edit` changes and the edit logs
//! that keep them with their history.
//!
//! - [`ops`] are the operations as documents hold them.
//! - `draft` is the network while operations change it, `evaluate` runs
//!   them on it, and `apply` carries the attributes into the patch.

mod apply;
pub mod dataset;
pub mod diff;
mod draft;
mod evaluate;
pub mod geojson;
pub mod log;
mod nearest;
pub mod ops;
mod osm_export;
mod osm_import;

pub(crate) use apply::{Edited, Progress, edited};
pub(crate) use draft::around;
pub use evaluate::{OperationReport, Snapped};
pub use nearest::{NearEdge, NearNode, Nearest, nearest};
pub use ops::Operation;
pub use osm_export::OsmExport;
pub use osm_import::{OsmImport, from_osm_changes};

#[cfg(test)]
mod tests;
