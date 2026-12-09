//! Arrow tables for bulk results: travel cost matrices, barebones route
//! batches, OD tables, service area features, accessibility rows and snapped
//! points, with Arrow IPC, Parquet and CSV encoders.
//!
//! The Arrow endpoints of the HTTP API and the Python bindings both build
//! their results here, from the same engine calls and result models as the
//! JSON endpoints.

use std::sync::Arc;

use anyhow::{Result, bail};
use arrow_array::types::Int8Type;
use arrow_array::{ArrayRef, DictionaryArray, Int8Array, StringArray};
use arrow_schema::{DataType, Field};

pub mod frames;
mod ipc;
mod matrix;
mod routes;
mod tables;
pub mod wkb;

pub use ipc::*;
pub use matrix::*;
pub use routes::*;
pub use tables::*;

pub use arrow_array::RecordBatch;
pub use arrow_schema::{Schema, SchemaRef};

/// Media type of an Arrow IPC stream.
pub const ARROW_STREAM_MIME: &str = "application/vnd.apache.arrow.stream";
pub const PARQUET_MIME: &str = "application/vnd.apache.parquet";
pub const CSV_MIME: &str = "text/csv; charset=utf-8";

/// Schema metadata: which table a stream holds.
pub const META_TABLE: &str = "netweevil:table";
/// Schema metadata: rows of the whole stream, known before the first batch.
pub const META_TOTAL_ROWS: &str = "netweevil:total_rows";
pub const META_ORIGIN_COUNT: &str = "netweevil:origin_count";
pub const META_DESTINATION_COUNT: &str = "netweevil:destination_count";
pub const META_DATASET_ID: &str = "netweevil:dataset_id";
pub const META_PROFILE_ID: &str = "netweevil:profile_id";

pub(crate) fn validate_coordinate(label: impl Fn() -> String, [lon, lat]: [f64; 2]) -> Result<()> {
    if !(lon.is_finite() && lat.is_finite())
        || !(-180.0..=180.0).contains(&lon)
        || !(-90.0..=90.0).contains(&lat)
    {
        bail!(
            "{} must be a finite [lon, lat] within geographic bounds",
            label()
        );
    }
    Ok(())
}

/// A dictionary-encoded label column: int8 codes into a short string list.
pub(crate) fn dictionary_field(name: &str) -> Field {
    Field::new(
        name,
        DataType::Dictionary(Box::new(DataType::Int8), Box::new(DataType::Utf8)),
        false,
    )
}

pub(crate) fn status_array(codes: impl Iterator<Item = i8>, labels: &[&str]) -> Result<ArrayRef> {
    let keys = Int8Array::from_iter_values(codes);
    let values: ArrayRef = Arc::new(StringArray::from_iter_values(labels.iter().copied()));
    Ok(Arc::new(DictionaryArray::<Int8Type>::try_new(
        keys, values,
    )?))
}

/// A WKB geometry column tagged as GeoArrow `geoarrow.wkb` in longitude and
/// latitude (OGC:CRS84), which GeoPandas, DuckDB spatial and GDAL read as
/// geometry.
pub(crate) fn geometry_field(name: &str) -> Field {
    Field::new(name, DataType::Binary, true).with_metadata(
        [
            (
                "ARROW:extension:name".to_string(),
                "geoarrow.wkb".to_string(),
            ),
            (
                "ARROW:extension:metadata".to_string(),
                r#"{"crs":"OGC:CRS84"}"#.to_string(),
            ),
        ]
        .into(),
    )
}

/// Whether a field is a [`geometry_field`].
pub fn is_geometry_field(field: &Field) -> bool {
    field
        .metadata()
        .get("ARROW:extension:name")
        .is_some_and(|name| name == "geoarrow.wkb")
}

#[cfg(test)]
mod tests;
