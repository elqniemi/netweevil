//! The compressed form of a catalogue, and the one in the binary.

use std::io::{Read, Write};

use anyhow::{Context, Result, ensure};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;

use crate::model::{CATALOG_SCHEMA_VERSION, Catalog};

/// A catalogue file that expands to more than this is not read.
const MAX_JSON_BYTES: u64 = 256 << 20;

/// Gzipped JSON. The same catalogue gives the same bytes: the header has no
/// time and no file name.
pub fn encode_catalog(catalog: &Catalog) -> Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(&serde_json::to_vec(catalog)?)?;
    Ok(encoder.finish()?)
}

pub fn decode_catalog(bytes: &[u8]) -> Result<Catalog> {
    let mut json = Vec::new();
    GzDecoder::new(bytes)
        .take(MAX_JSON_BYTES + 1)
        .read_to_end(&mut json)
        .context("expanding the feed catalogue")?;
    ensure!(
        json.len() as u64 <= MAX_JSON_BYTES,
        "the feed catalogue is too large"
    );
    #[derive(serde::Deserialize)]
    struct Version {
        schema_version: u32,
    }
    let version: Version = serde_json::from_slice(&json).context("reading the feed catalogue")?;
    ensure!(
        version.schema_version == CATALOG_SCHEMA_VERSION,
        "the feed catalogue has schema version {}; this version of NetWeevil reads {CATALOG_SCHEMA_VERSION}",
        version.schema_version
    );
    serde_json::from_slice(&json).context("reading the feed catalogue")
}

/// The catalogue that was built into the binary. `None` in a build without
/// the `snapshot` feature.
pub fn embedded_catalog() -> Option<Result<Catalog>> {
    #[cfg(feature = "snapshot")]
    {
        Some(decode_catalog(include_bytes!("../data/catalog.json.gz")))
    }
    #[cfg(not(feature = "snapshot"))]
    {
        None
    }
}
