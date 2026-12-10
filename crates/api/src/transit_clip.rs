//! The `clip` object of a transit import: a region and filters for the GTFS
//! importer. The CLI builds the same object from its flags.

use anyhow::{Context, Result, bail, ensure};
use netweevil_core::TopologyBundle;
use netweevil_persist::{WorkspacePaths, read_dataset_manifest, read_topology_bundle};
use netweevil_transit::{
    DEFAULT_CLIP_BUFFER_M, DEFAULT_CLIP_OUTSIDE_STOPS, GtfsClipOptions, GtfsRegion, GtfsTripPolicy,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Which part of a GTFS feed an import keeps. One of `dataset`, `bbox` and
/// `polygon` gives the region; without a region the filters apply to the
/// whole feed.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitClipRequest {
    /// Id of an imported street dataset. The region is the area that the
    /// nodes of the dataset cover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset: Option<String>,
    /// With `dataset`: only the nodes in this country or state. An ISO code
    /// (`NL`, `NL-GR`) or a name. The dataset needs administrative areas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_area: Option<String>,
    /// `[west, south, east, north]` in degrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[f64; 4]>,
    /// GeoJSON with `Polygon` or `MultiPolygon` geometry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polygon: Option<Value>,
    /// Margin around the region in metres. Default 2000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer_m: Option<f64>,
    /// `touching` (default), `inside` or `whole`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trips: Option<GtfsTripPolicy>,
    /// Calls kept outside the region on each side of a `touching` trip.
    /// Default 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside_stops: Option<u32>,
    /// `agency_id` values to keep.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agencies: Vec<String>,
    /// GTFS `route_type` values to keep.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub route_types: Vec<u32>,
    /// `route_id` values to keep.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<String>,
}

impl TransitClipRequest {
    fn has_region(&self) -> bool {
        self.dataset.is_some() || self.bbox.is_some() || self.polygon.is_some()
    }

    /// True when the object asks for nothing, so the import is the plain one.
    pub fn is_empty(&self) -> bool {
        !self.has_region()
            && self.admin_area.is_none()
            && self.buffer_m.is_none()
            && self.trips.is_none()
            && self.outside_stops.is_none()
            && self.agencies.is_empty()
            && self.route_types.is_empty()
            && self.routes.is_empty()
    }

    /// Checks the fields that need no data.
    pub fn validate(&self) -> Result<()> {
        let regions = [
            self.dataset.is_some(),
            self.bbox.is_some(),
            self.polygon.is_some(),
        ];
        ensure!(
            regions.iter().filter(|given| **given).count() <= 1,
            "give one region: `dataset`, `bbox` or `polygon`"
        );
        ensure!(
            self.admin_area.is_none() || self.dataset.is_some(),
            "`admin_area` needs `dataset`"
        );
        ensure!(
            self.has_region()
                || (self.buffer_m.is_none()
                    && self.trips.is_none()
                    && self.outside_stops.is_none()),
            "`buffer_m`, `trips` and `outside_stops` need a region: `dataset`, `bbox` or `polygon`"
        );
        if let Some(buffer_m) = self.buffer_m {
            ensure!(
                buffer_m.is_finite() && (0.0..=200_000.0).contains(&buffer_m),
                "`buffer_m` is from 0 to 200000"
            );
        }
        Ok(())
    }

    /// The filter options. `loaded` is the topology of the loaded dataset,
    /// when it is the dataset of the request; otherwise the topology is read
    /// from the workspace.
    pub fn resolve(
        &self,
        paths: &WorkspacePaths,
        loaded: Option<&TopologyBundle>,
    ) -> Result<GtfsClipOptions> {
        self.validate()?;
        let buffer_m = self.buffer_m.unwrap_or(DEFAULT_CLIP_BUFFER_M);
        let region = if let Some(dataset_id) = &self.dataset {
            Some(match loaded {
                Some(topology) => self.dataset_region(dataset_id, topology, buffer_m)?,
                None => {
                    let manifest = read_dataset_manifest(paths, dataset_id)
                        .with_context(|| format!("dataset '{dataset_id}' was not found"))?;
                    let bundle = manifest
                        .topology_bundle
                        .with_context(|| format!("dataset '{dataset_id}' has no topology"))?;
                    let topology = read_topology_bundle(&bundle.path)
                        .with_context(|| format!("reading topology bundle {}", bundle.path))?;
                    self.dataset_region(dataset_id, &topology, buffer_m)?
                }
            })
        } else if let Some(bbox) = self.bbox {
            Some(GtfsRegion::bbox(bbox, buffer_m)?)
        } else if let Some(polygon) = &self.polygon {
            Some(GtfsRegion::geojson(polygon, buffer_m)?)
        } else {
            None
        };
        Ok(GtfsClipOptions {
            region,
            trips: self.trips.unwrap_or_default(),
            outside_stops: self.outside_stops.unwrap_or(DEFAULT_CLIP_OUTSIDE_STOPS),
            service_start_date: None,
            service_days: None,
            agencies: self.agencies.clone(),
            route_types: self.route_types.clone(),
            routes: self.routes.clone(),
        })
    }

    fn dataset_region(
        &self,
        dataset_id: &str,
        topology: &TopologyBundle,
        buffer_m: f64,
    ) -> Result<GtfsRegion> {
        let nodes = &topology.nodes;
        let Some(wanted) = &self.admin_area else {
            return GtfsRegion::points(nodes.iter().map(|node| (node.lon(), node.lat())), buffer_m)
                .with_context(|| format!("dataset '{dataset_id}' has no nodes"));
        };
        let regions = &topology.regions;
        ensure!(
            regions.has_admin_areas(),
            "dataset '{dataset_id}' has no administrative areas; import it with boundaries, or use `bbox` or `polygon`"
        );
        let matches =
            |value: Option<&str>| value.is_some_and(|value| value.eq_ignore_ascii_case(wanted));
        let selected = regions
            .admin_areas
            .iter()
            .map(|area| {
                matches(area.country())
                    || matches(area.country_name.as_deref())
                    || matches(area.state_code.as_deref())
                    || matches(area.state_name.as_deref())
            })
            .collect::<Vec<_>>();
        if !selected.contains(&true) {
            let mut known = regions
                .admin_areas
                .iter()
                .filter_map(|area| {
                    area.state_code
                        .clone()
                        .or_else(|| area.country().map(str::to_string))
                })
                .collect::<Vec<_>>();
            known.sort();
            known.dedup();
            bail!(
                "dataset '{dataset_id}' has no administrative area '{wanted}'; it has {}",
                known.join(", ")
            );
        }
        let points = nodes
            .iter()
            .zip(&regions.node_admin_area)
            .filter(|(_, area)| selected.get(**area as usize).copied().unwrap_or(false))
            .map(|(node, _)| (node.lon(), node.lat()));
        GtfsRegion::points(points, buffer_m)
            .with_context(|| format!("no node of dataset '{dataset_id}' is in '{wanted}'"))
    }
}
