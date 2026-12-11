//! The request, the cell layers and the indoor closures of a scenario.

use std::collections::{BTreeMap, HashMap};

use axum::body::Bytes;
use netweevil_core::TopologyBundle;
use netweevil_h3::CellLayer;
use netweevil_scenario::compare::Analysis;
use netweevil_scenario::{
    DataChanges, DataShare, IndoorOperation, ResolvedScenario, ScenarioError, TransitChanges,
};
use netweevil_site::SiteCatalog;
use netweevil_site::netweevil_indoor::Closure;
use netweevil_siting::{CandidateSource, DemandSource};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::ApiError;
use crate::state::ApiState;

/// Data that a handler uses in place of the stored one.
pub(crate) struct ScenarioData {
    pub(crate) layers: BTreeMap<String, CellLayer>,
    pub(crate) sites: Option<SiteCatalog>,
}

/// What the `demand`, `places`, `indoor`, `transit` and `feeds` changes
/// make of one request.
#[derive(Default)]
pub(super) struct Data {
    pub(super) share: DataShare,
    pub(super) inactive: Vec<String>,
    /// Empty when nothing of the request differs.
    pub(super) key: String,
    /// The timetable edits that the scenario adds, for the vehicle figures.
    pub(super) transit_edits: Vec<Value>,
}

impl Data {
    pub(super) fn of(
        state: &ApiState,
        scenario: &ResolvedScenario,
        topology: &TopologyBundle,
        analysis: Analysis,
        body: &Bytes,
    ) -> Result<Self, ApiError> {
        let mut data = Self::of_data(state, scenario, topology, analysis, body)?;
        let transit = TransitChanges::of(scenario, topology)?;
        data.inactive.extend(transit.inactive.iter().cloned());
        if transit.is_empty() {
            return Ok(data);
        }
        let lookup = super::transit::Lookup::new(state);
        let current = data.share.body.as_deref().unwrap_or(body);
        let share = transit.apply(analysis, current, &lookup)?;
        if share.body.is_some() {
            data.share.body = share.body;
            data.key = format!("{}{}", data.key, share.key);
            data.transit_edits = share.edits;
        }
        data.share.applied.extend(share.applied);
        data.share.not_applicable.extend(share.not_applicable);
        data.share.warnings.extend(share.warnings);
        Ok(data)
    }

    fn of_data(
        state: &ApiState,
        scenario: &ResolvedScenario,
        topology: &TopologyBundle,
        analysis: Analysis,
        body: &Bytes,
    ) -> Result<Self, ApiError> {
        let changes = DataChanges::of(scenario, topology)?;
        let mut data = Self {
            inactive: changes.inactive.clone(),
            ..Default::default()
        };
        if changes.is_empty() {
            return Ok(data);
        }
        let points = (analysis == Analysis::LocationAllocation)
            .then(|| siting_points(body))
            .transpose()?
            .flatten();
        let body = points.as_deref().unwrap_or(body);
        data.share = changes.apply(analysis, body, &|id| {
            crate::h3::layers::load_layer(state, id)
                .map_err(|error| ScenarioError::invalid(error.into_parts().1))
        })?;
        check_sites(state, &mut data.share)?;
        if !data.share.applied.is_empty() {
            data.key = changes.key;
        }
        Ok(data)
    }

    /// `state` with the layers and sites of the scenario.
    pub(super) fn state(&self, state: &ApiState) -> Option<ApiState> {
        if self.share.layers.is_empty() && self.share.indoor.is_empty() {
            return None;
        }
        let closures = self
            .share
            .indoor
            .iter()
            .map(|(site, operations)| (site.clone(), operations.iter().map(closure).collect()))
            .collect::<HashMap<_, _>>();
        Some(state.with_data(ScenarioData {
            layers: self.share.layers.clone(),
            sites: (!closures.is_empty()).then(|| state.workspace.indoor.with_closures(closures)),
        }))
    }
}

fn closure(operation: &IndoorOperation) -> Closure {
    Closure {
        reason: operation.reason.clone(),
        elements: operation.elements.clone(),
        spaces: operation.spaces.clone(),
        wait: operation.wait_s,
        ..Default::default()
    }
}

/// Names ids that a site does not have.
fn check_sites(state: &ApiState, share: &mut DataShare) -> Result<(), ApiError> {
    for (site_id, operations) in &share.indoor {
        if let Some(wait) = operations
            .iter()
            .filter_map(|o| o.wait_s)
            .find(|w| !(w.is_finite() && *w >= 0.0))
        {
            return Err(ScenarioError::invalid(format!("'wait_s' is {wait}")).into());
        }
        for id in unknown_elements(&state.workspace.indoor, site_id, operations)? {
            share
                .warnings
                .push(format!("the site '{site_id}' has no element '{id}'"));
        }
    }
    Ok(())
}

/// Ids of `operations` that the site does not have.
pub(super) fn unknown_elements(
    sites: &SiteCatalog,
    site_id: &str,
    operations: &[IndoorOperation],
) -> Result<Vec<String>, ApiError> {
    let site = sites
        .get(site_id)
        .map_err(|error| ScenarioError::invalid(format!("site '{site_id}': {error:#}")))?;
    let closures = operations.iter().map(closure).collect::<Vec<_>>();
    Ok(site.unknown_elements(&closures))
}

/// The body with demand and candidates of a GeoJSON or CSV table as points.
fn siting_points(body: &[u8]) -> Result<Option<Vec<u8>>, ApiError> {
    let Ok(mut document) = serde_json::from_slice::<Value>(body) else {
        return Ok(None);
    };
    if !document["request"].is_object() {
        return Ok(None);
    }
    fn read<T: DeserializeOwned + Serialize>(
        source: &mut Value,
        table: impl FnOnce(T) -> anyhow::Result<T>,
    ) -> anyhow::Result<bool> {
        if !matches!(source["type"].as_str(), Some("geojson" | "csv")) {
            return Ok(false);
        }
        *source = serde_json::to_value(table(serde_json::from_value(source.take())?)?)?;
        Ok(true)
    }
    let wrong = |error: anyhow::Error| ApiError::from(ScenarioError::invalid(format!("{error:#}")));
    let request = &mut document["request"];
    let demand = read(&mut request["demand"], DemandSource::read_table).map_err(wrong)?;
    let sites = read(&mut request["candidates"], CandidateSource::read_table).map_err(wrong)?;
    Ok((demand || sites).then(|| document.to_string().into_bytes()))
}
