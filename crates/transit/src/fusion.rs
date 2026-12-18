use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use rayon::prelude::*;
use serde::Deserialize;

use crate::csr::Csr;
use crate::model::{
    AccessMode, TRANSIT_STOP_BINDING_SCHEMA_VERSION, TRANSIT_TRANSFER_TABLE_SCHEMA_VERSION,
    TransitBundle, TransitNetworkTransfer, TransitStop, TransitStopBinding,
    TransitStopBindingSummary, TransitStopBindingTable, TransitStopBindingTarget,
    TransitStreetPath, TransitTransferBuildOptions, TransitTransferTable,
};
use crate::runtime::{StopCandidate, StopSpatialIndex, StreetTimeEstimator};
use crate::transfer_pack::{
    PackedTransitTransferTable, TransferPacker, TransferTableHeader, validate_network_path,
    write_packed_transit_transfer_table,
};

pub fn load_transit_stop_bindings(path: impl AsRef<Path>) -> Result<TransitStopBindingTable> {
    let path = path.as_ref();
    let raw = fs::read_to_string(path)
        .with_context(|| format!("reading transit stop bindings {}", path.display()))?;
    let raw = raw.trim_start_matches('\u{feff}');
    let table = match path.extension().and_then(|extension| extension.to_str()) {
        Some(extension) if extension.eq_ignore_ascii_case("csv") => parse_stop_binding_csv(raw)?,
        Some(extension) if extension.eq_ignore_ascii_case("json") => {
            serde_json::from_str(raw).context("parsing JSON transit stop bindings")?
        }
        other => bail!(
            "unsupported transit stop binding extension {:?}; use .json or .csv",
            other
        ),
    };
    validate_stop_binding_table(&table)?;
    Ok(table)
}

/// Atomically replaces the bundle's stop bindings with the supplied table.
/// Unknown stops or invalid targets leave the existing bundle unchanged.
pub fn apply_transit_stop_bindings(
    bundle: &mut TransitBundle,
    table: &TransitStopBindingTable,
) -> Result<TransitStopBindingSummary> {
    validate_stop_binding_table(table)?;
    if let Some(feed_id) = table.feed_id.as_deref()
        && feed_id != bundle.feed_id
    {
        bail!(
            "stop binding feed_id '{}' does not match transit bundle '{}'",
            feed_id,
            bundle.feed_id
        );
    }

    let stop_by_id = bundle
        .stops
        .iter()
        .enumerate()
        .map(|(index, stop)| (stop.stop_id.clone(), index))
        .collect::<HashMap<_, _>>();
    let mut unknown = Vec::new();
    let mut assignments = Vec::with_capacity(table.bindings.len());
    for binding in &table.bindings {
        let Some(&stop_index) = stop_by_id.get(&binding.stop_id) else {
            unknown.push(binding.stop_id.clone());
            continue;
        };
        assignments.push((stop_index, binding.target.clone()));
    }
    if !unknown.is_empty() {
        unknown.sort();
        bail!(
            "stop binding table contains {} unknown stop_id value(s): {}",
            unknown.len(),
            unknown.into_iter().take(10).collect::<Vec<_>>().join(", ")
        );
    }
    for stop in &mut bundle.stops {
        stop.binding = None;
    }
    for (stop_index, target) in assignments {
        bundle.stops[stop_index].binding = Some(target);
    }
    let bound_stop_count = bundle
        .stops
        .iter()
        .filter(|stop| stop.binding.is_some())
        .count();
    Ok(TransitStopBindingSummary {
        feed_id: bundle.feed_id.clone(),
        supplied_binding_count: table.bindings.len(),
        bound_stop_count,
        unbound_stop_count: bundle.stops.len().saturating_sub(bound_stop_count),
    })
}

fn validate_stop_binding_table(table: &TransitStopBindingTable) -> Result<()> {
    if table.schema_version != TRANSIT_STOP_BINDING_SCHEMA_VERSION {
        bail!(
            "unsupported transit stop binding schema version {}; expected {}",
            table.schema_version,
            TRANSIT_STOP_BINDING_SCHEMA_VERSION
        );
    }
    let mut seen = HashSet::new();
    for binding in &table.bindings {
        if binding.stop_id.trim().is_empty() {
            bail!("transit stop binding has an empty stop_id");
        }
        if !seen.insert(binding.stop_id.as_str()) {
            bail!("duplicate transit stop binding for '{}'", binding.stop_id);
        }
        validate_binding_target(&binding.stop_id, &binding.target)?;
    }
    Ok(())
}

fn validate_binding_target(stop_id: &str, target: &TransitStopBindingTarget) -> Result<()> {
    match target {
        TransitStopBindingTarget::Node { .. } => {}
        TransitStopBindingTarget::Edge { fraction, .. } => {
            if fraction
                .is_some_and(|fraction| !fraction.is_finite() || !(0.0..=1.0).contains(&fraction))
            {
                bail!("edge binding for stop '{stop_id}' has fraction outside [0, 1]");
            }
        }
        TransitStopBindingTarget::Coordinate {
            lon,
            lat,
            z,
            z_window_m,
            ..
        } => {
            if !lon.is_finite()
                || !lat.is_finite()
                || z.is_some_and(|z| !z.is_finite())
                || z_window_m.is_some_and(|window| !window.is_finite() || window < 0.0)
            {
                bail!("coordinate binding for stop '{stop_id}' contains a non-finite value");
            }
            if !(-180.0..=180.0).contains(lon) || !(-90.0..=90.0).contains(lat) {
                bail!("coordinate binding for stop '{stop_id}' is outside WGS84 bounds");
            }
        }
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct CsvStopBinding {
    stop_id: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    node_id: Option<u32>,
    #[serde(default)]
    edge_id: Option<u32>,
    #[serde(default)]
    fraction: Option<f64>,
    #[serde(default)]
    lon: Option<f64>,
    #[serde(default)]
    lat: Option<f64>,
    #[serde(default)]
    z: Option<f64>,
    #[serde(default)]
    z_window_m: Option<f64>,
    #[serde(default)]
    attribute_filter: String,
}

fn parse_stop_binding_csv(raw: &str) -> Result<TransitStopBindingTable> {
    let mut reader = csv::Reader::from_reader(raw.as_bytes());
    let mut bindings = Vec::new();
    for row in reader.deserialize::<CsvStopBinding>() {
        let row = row.context("parsing CSV transit stop binding")?;
        let inferred_kind = if row.node_id.is_some() {
            "node"
        } else if row.edge_id.is_some() {
            "edge"
        } else if row.lon.is_some()
            || row.lat.is_some()
            || row.z.is_some()
            || row.z_window_m.is_some()
        {
            "coordinate"
        } else {
            ""
        };
        let kind = if row.kind.trim().is_empty() {
            inferred_kind
        } else {
            row.kind.trim()
        };
        let target = match kind {
            "node" => TransitStopBindingTarget::Node {
                node_id: row
                    .node_id
                    .ok_or_else(|| anyhow!("node binding '{}' is missing node_id", row.stop_id))?,
            },
            "edge" => TransitStopBindingTarget::Edge {
                edge_id: row
                    .edge_id
                    .ok_or_else(|| anyhow!("edge binding '{}' is missing edge_id", row.stop_id))?,
                fraction: row.fraction,
            },
            "coordinate" => TransitStopBindingTarget::Coordinate {
                lon: row.lon.ok_or_else(|| {
                    anyhow!("coordinate binding '{}' is missing lon", row.stop_id)
                })?,
                lat: row.lat.ok_or_else(|| {
                    anyhow!("coordinate binding '{}' is missing lat", row.stop_id)
                })?,
                z: row.z,
                z_window_m: row.z_window_m,
                attribute_filter: if row.attribute_filter.trim().is_empty() {
                    BTreeMap::new()
                } else {
                    serde_json::from_str(&row.attribute_filter).with_context(|| {
                        format!(
                            "parsing attribute_filter for transit stop binding '{}'",
                            row.stop_id
                        )
                    })?
                },
            },
            other => bail!(
                "transit stop binding '{}' has unsupported kind '{}'",
                row.stop_id,
                other
            ),
        };
        bindings.push(TransitStopBinding {
            stop_id: row.stop_id,
            target,
        });
    }
    Ok(TransitStopBindingTable {
        schema_version: TRANSIT_STOP_BINDING_SCHEMA_VERSION,
        feed_id: None,
        bindings,
    })
}

/// Origins processed per parallel batch while building a table. Each batch's
/// expanded paths are packed before the next batch starts, which bounds the
/// build's peak memory regardless of feed size.
const TRANSFER_BUILD_BATCH_STOPS: usize = 512;

/// Builds the expanded table. Hosts that only persist or route with the
/// table should use [`build_packed_transit_transfer_table`], which never holds
/// every expanded path at once.
pub fn build_transit_transfer_table(
    bundle: &TransitBundle,
    options: &TransitTransferBuildOptions,
    estimator: &dyn StreetTimeEstimator,
) -> Result<TransitTransferTable> {
    build_packed_transit_transfer_table(bundle, options, estimator)?.to_table()
}

/// Routes every stop to its nearest neighbours within
/// `max_transfer_distance_m` and packs the paths origin by origin. Origins are
/// ordered by stop id; each origin's transfers by straight-line distance,
/// then target stop id.
pub fn build_packed_transit_transfer_table(
    bundle: &TransitBundle,
    options: &TransitTransferBuildOptions,
    estimator: &dyn StreetTimeEstimator,
) -> Result<PackedTransitTransferTable> {
    build_packed_transfer_table_where(bundle, options, estimator, |_, _| true)
}

/// The same for the pairs of stops that `wanted` keeps, as for the links
/// between two feeds.
pub fn build_packed_transfer_table_where(
    bundle: &TransitBundle,
    options: &TransitTransferBuildOptions,
    estimator: &dyn StreetTimeEstimator,
    wanted: impl Fn(usize, usize) -> bool + Sync,
) -> Result<PackedTransitTransferTable> {
    if options.profile_id.trim().is_empty() {
        bail!("transfer profile_id must not be empty");
    }
    if options.dataset_id.trim().is_empty() {
        bail!("transfer dataset_id must not be empty");
    }
    if !options.max_transfer_distance_m.is_finite() || options.max_transfer_distance_m <= 0.0 {
        bail!("max_transfer_distance_m must be a positive finite value");
    }
    if options.max_candidates_per_stop == 0 {
        bail!("max_candidates_per_stop must be greater than zero");
    }

    let spatial_index = StopSpatialIndex::new(&bundle.stops);
    let mut origins = (0..bundle.stops.len()).collect::<Vec<_>>();
    origins.sort_by(|left, right| {
        bundle.stops[*left]
            .stop_id
            .cmp(&bundle.stops[*right].stop_id)
    });
    let mut packer = TransferPacker::new(TransferTableHeader {
        schema_version: TRANSIT_TRANSFER_TABLE_SCHEMA_VERSION,
        feed_id: bundle.feed_id.clone(),
        dataset_id: options.dataset_id.clone(),
        profile_id: options.profile_id.clone(),
        max_transfer_distance_m: options.max_transfer_distance_m,
    });
    let stage = netweevil_core::progress::stage("transfer stops", origins.len() as u64);
    for batch in origins.chunks(TRANSFER_BUILD_BATCH_STOPS) {
        stage.check()?;
        let routed = batch
            .par_iter()
            .map(|&from_index| {
                route_origin(
                    bundle,
                    &spatial_index,
                    options,
                    estimator,
                    from_index,
                    &wanted,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        for (&from_index, transfers) in batch.iter().zip(&routed) {
            packer.push_group(
                bundle.stops[from_index].stop_id.as_str(),
                transfers.iter().map(|(to_index, distance_m, path)| {
                    (bundle.stops[*to_index].stop_id.as_str(), *distance_m, path)
                }),
            )?;
        }
        stage.advance(batch.len() as u64);
    }
    drop(stage);
    let table = packer.finish();
    validate_transfer_table_header(&table)?;
    Ok(table)
}

/// The transfers of one origin stop, as a table build routes them: the
/// nearest stops within the distance, then the street path to each, ordered
/// by straight-line distance and stop id.
fn route_origin(
    bundle: &TransitBundle,
    spatial_index: &StopSpatialIndex,
    options: &TransitTransferBuildOptions,
    estimator: &dyn StreetTimeEstimator,
    from_index: usize,
    wanted: &(impl Fn(usize, usize) -> bool + Sync),
) -> Result<Vec<(usize, f64, TransitStreetPath)>> {
    let from = &bundle.stops[from_index];
    let mut candidates =
        spatial_index.nearby_stops(bundle, from.lon, from.lat, options.max_transfer_distance_m);
    candidates.retain(|candidate| {
        let to_index = candidate.stop_index as usize;
        to_index != from_index && wanted(from_index, to_index)
    });
    candidates.sort_by(|left, right| {
        left.distance_m
            .total_cmp(&right.distance_m)
            .then_with(|| left.stop_index.cmp(&right.stop_index))
    });
    candidates.truncate(options.max_candidates_per_stop);
    let mut transfers = Vec::new();
    for candidate in candidates {
        let to = &bundle.stops[candidate.stop_index as usize];
        let Some(path) = estimator.stop_to_stop_path(AccessMode::Walk, from, to) else {
            continue;
        };
        validate_network_path(from.stop_id.as_str(), to.stop_id.as_str(), &path)?;
        transfers.push((candidate.stop_index as usize, candidate.distance_m, path));
    }
    transfers.sort_by(|left, right| {
        left.1.total_cmp(&right.1).then_with(|| {
            bundle.stops[left.0]
                .stop_id
                .cmp(&bundle.stops[right.0].stop_id)
        })
    });
    Ok(transfers)
}

/// Routes again the transfers of the stops near changed streets, for a
/// scenario that changes the streets under a routed transfer table.
///
/// `segments` are the changed streets as straight lines `[[lon, lat], [lon,
/// lat]]`. An origin stop is routed again when a segment is closer to it than
/// its longest walk would go at `max_walk_speed_mps`, and at least than the
/// transfer distance of the table: only then can a path of the stop use the
/// street, before or after the change. Other origins keep their transfers.
/// `None` when no stop is that close. The second value is the number of
/// origins that were routed again.
pub fn reroute_transfers_near(
    bundle: &TransitBundle,
    table: &PackedTransitTransferTable,
    estimator: &dyn StreetTimeEstimator,
    segments: &[[[f64; 2]; 2]],
    max_walk_speed_mps: f64,
) -> Result<Option<(PackedTransitTransferTable, usize)>> {
    if segments.is_empty() {
        return Ok(None);
    }
    let longest = table.longest_walk_s();
    let reach_m = |stop: &TransitStop| {
        let walk_s = longest.get(stop.stop_id.as_str()).copied().unwrap_or(0);
        (f64::from(walk_s) * max_walk_speed_mps).max(table.max_transfer_distance_m)
    };
    let widest_m = bundle
        .stops
        .iter()
        .map(reach_m)
        .fold(table.max_transfer_distance_m, f64::max);
    let (mut west, mut south, mut east, mut north) = (180.0_f64, 90.0_f64, -180.0_f64, -90.0_f64);
    for point in segments.iter().flatten() {
        west = west.min(point[0]);
        east = east.max(point[0]);
        south = south.min(point[1]);
        north = north.max(point[1]);
    }
    let margin_lat = widest_m / 111_000.0;
    let margin_lon = margin_lat / ((south.abs().max(north.abs())).to_radians().cos().max(0.05));
    let origins = bundle
        .stops
        .iter()
        .enumerate()
        .filter(|(_, stop)| {
            stop.lon >= west - margin_lon
                && stop.lon <= east + margin_lon
                && stop.lat >= south - margin_lat
                && stop.lat <= north + margin_lat
        })
        .filter(|(_, stop)| {
            let reach = reach_m(stop);
            segments
                .iter()
                .any(|segment| distance_to_segment_m(stop.lon, stop.lat, segment) <= reach)
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if origins.is_empty() {
        return Ok(None);
    }
    let options = TransitTransferBuildOptions {
        dataset_id: table.dataset_id.clone(),
        profile_id: table.profile_id.clone(),
        max_transfer_distance_m: table.max_transfer_distance_m,
        max_candidates_per_stop: table
            .most_transfers_per_origin()
            .max(TransitTransferBuildOptions::default().max_candidates_per_stop),
    };
    let spatial_index = StopSpatialIndex::new(&bundle.stops);
    let everything = |_: usize, _: usize| true;
    let routed = origins
        .par_iter()
        .map(|&from_index| {
            let transfers = route_origin(
                bundle,
                &spatial_index,
                &options,
                estimator,
                from_index,
                &everything,
            )?;
            Ok((
                bundle.stops[from_index].stop_id.clone(),
                transfers
                    .into_iter()
                    .map(|(to, distance_m, path)| {
                        (bundle.stops[to].stop_id.clone(), distance_m, path)
                    })
                    .collect(),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let count = routed.len();
    Ok(Some((table.with_origins_replaced(&routed)?, count)))
}

/// Metres from a point to a straight line between two places, in a plane
/// around the point.
fn distance_to_segment_m(lon: f64, lat: f64, segment: &[[f64; 2]; 2]) -> f64 {
    let scale_x = 111_320.0 * lat.to_radians().cos();
    let scale_y = 110_540.0;
    let to_plane = |point: [f64; 2]| [(point[0] - lon) * scale_x, (point[1] - lat) * scale_y];
    let (a, b) = (to_plane(segment[0]), to_plane(segment[1]));
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let length = dx * dx + dy * dy;
    let share = if length > 0.0 {
        (-(a[0] * dx + a[1] * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (x, y) = (a[0] + share * dx, a[1] + share * dy);
    (x * x + y * y).sqrt()
}

/// Writes the packed binary layout, or an expanded JSON document for paths
/// ending in `.json`.
pub fn write_transit_transfer_table(
    path: impl AsRef<Path>,
    table: &TransitTransferTable,
) -> Result<()> {
    // Packing validates every path, so both layouts reject the same input.
    let packed = PackedTransitTransferTable::from_table(table)?;
    validate_transfer_table_header(&packed)?;
    write_packed_transit_transfer_table(path, &packed)
}

/// Reads a table in its expanded form. Routers should prefer
/// [`read_packed_transit_transfer_table`], which keeps paths packed.
pub fn read_transit_transfer_table(path: impl AsRef<Path>) -> Result<TransitTransferTable> {
    read_packed_transit_transfer_table(path)?.to_table()
}

/// Reads a packed binary table, or packs an expanded `.json` table.
pub fn read_packed_transit_transfer_table(
    path: impl AsRef<Path>,
) -> Result<PackedTransitTransferTable> {
    let path = path.as_ref();
    let table = if path.extension().and_then(|extension| extension.to_str()) == Some("json") {
        let raw =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let table: TransitTransferTable = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
            .with_context(|| format!("parsing transit transfer table {}", path.display()))?;
        PackedTransitTransferTable::from_table(&table)
            .with_context(|| format!("packing transit transfer table {}", path.display()))?
    } else {
        crate::transfer_pack::read_packed_file(path)?
    };
    validate_transfer_table_header(&table)?;
    Ok(table)
}

fn validate_transfer_table_header(table: &PackedTransitTransferTable) -> Result<()> {
    if table.schema_version != TRANSIT_TRANSFER_TABLE_SCHEMA_VERSION {
        bail!(
            "unsupported transit transfer table schema version {}; expected {}",
            table.schema_version,
            TRANSIT_TRANSFER_TABLE_SCHEMA_VERSION
        );
    }
    if table.feed_id.trim().is_empty()
        || table.dataset_id.trim().is_empty()
        || table.profile_id.trim().is_empty()
    {
        bail!("transit transfer table feed_id, dataset_id, and profile_id must not be empty");
    }
    if !table.max_transfer_distance_m.is_finite() || table.max_transfer_distance_m <= 0.0 {
        bail!("transit transfer table has invalid max_transfer_distance_m");
    }
    Ok(())
}

/// Per-stop transfer adjacency for routing. Candidates reference their packed
/// transfer by index; paths are materialized only for returned legs.
pub fn index_transit_transfer_table(
    bundle: &TransitBundle,
    table: &PackedTransitTransferTable,
) -> Result<Csr<StopCandidate>> {
    let stop_by_id = bundle
        .stops
        .iter()
        .enumerate()
        .map(|(index, stop)| (stop.stop_id.as_str(), index as u32))
        .collect::<HashMap<_, _>>();
    index_transit_transfers(
        &bundle.feed_id,
        bundle.stops.len(),
        |stop_id| stop_by_id.get(stop_id).copied(),
        table,
    )
}

/// [`index_transit_transfer_table`] for any store of stops.
pub fn index_transit_transfers(
    feed_id: &str,
    stop_count: usize,
    stop_by_id: impl Fn(&str) -> Option<u32>,
    table: &PackedTransitTransferTable,
) -> Result<Csr<StopCandidate>> {
    validate_transfer_table_header(table)?;
    if table.feed_id != feed_id {
        bail!(
            "transfer table feed_id '{}' does not match transit bundle '{}'",
            table.feed_id,
            feed_id
        );
    }
    let mut transfers = Vec::with_capacity(table.len());
    let mut seen = HashSet::with_capacity(table.len());
    for entry in table.entries() {
        let from_index = stop_by_id(entry.from_stop_id).ok_or_else(|| {
            anyhow!(
                "transfer table references unknown from_stop_id '{}'",
                entry.from_stop_id
            )
        })?;
        let to_index = stop_by_id(entry.to_stop_id).ok_or_else(|| {
            anyhow!(
                "transfer table references unknown to_stop_id '{}'",
                entry.to_stop_id
            )
        })?;
        if from_index == to_index {
            bail!(
                "transfer table contains a self-transfer for '{}'",
                entry.from_stop_id
            );
        }
        if !seen.insert((from_index, to_index)) {
            bail!(
                "transfer table contains duplicate transfer '{} -> {}'",
                entry.from_stop_id,
                entry.to_stop_id
            );
        }
        if !entry.straight_line_distance_m.is_finite() || entry.straight_line_distance_m < 0.0 {
            bail!(
                "transfer table entry '{} -> {}' has invalid straight-line distance",
                entry.from_stop_id,
                entry.to_stop_id
            );
        }
        transfers.push((
            from_index,
            StopCandidate::network(
                to_index,
                entry.straight_line_distance_m,
                entry.transfer,
                entry.travel_time_s,
            ),
        ));
    }
    drop(seen);
    let mut indexed = Csr::group(stop_count, transfers.iter().copied());
    indexed.for_each_row_mut(|candidates| {
        candidates.sort_by(|left, right| {
            left.distance_m
                .total_cmp(&right.distance_m)
                .then_with(|| left.stop_index.cmp(&right.stop_index))
        });
    });
    Ok(indexed)
}

/// Convenience for hosts constructing a table entry directly from a path.
pub fn network_transfer(
    from_stop_id: impl Into<String>,
    to_stop_id: impl Into<String>,
    straight_line_distance_m: f64,
    path: TransitStreetPath,
) -> TransitNetworkTransfer {
    TransitNetworkTransfer {
        from_stop_id: from_stop_id.into(),
        to_stop_id: to_stop_id.into(),
        straight_line_distance_m,
        path,
    }
}
