//! The check of the stored documents after an update of a dataset.

use anyhow::{Context, Result};
use netweevil_persist::manifest::now_rfc3339;
use netweevil_persist::{
    WorkspacePaths, read_dataset_manifest, read_edge_name_bundle, read_topology_bundle,
};
use netweevil_scenario::base::{
    Base, CheckStatus, SavedVersion, check, save_migrated, stored_documents,
};
use netweevil_scenario::store::SaveOptions;
use netweevil_scenario::{FileStore, ScenarioError};
use netweevil_site::SiteCatalog;
use serde::Serialize;
use serde_json::Value;

use super::data::unknown_elements;

/// What an update of a dataset does to the stored parts, scenarios and
/// plans that were made on it.
#[derive(Debug, Clone, Serialize)]
pub struct PlannerUpdate {
    /// The worst status of all changes.
    pub status: CheckStatus,
    pub checked: usize,
    /// The documents with a change that is not `ok`, as in the answer of
    /// `POST /v1/planner/check`.
    pub documents: Vec<Value>,
    /// New versions with the edge ids of the updated dataset.
    pub saved: Vec<SavedVersion>,
}

/// Compares the stored planner documents of a dataset with its current
/// build. `None` when there are no such documents; nothing is loaded then.
/// With `migrate`, documents whose edge ids moved get a new version.
pub fn check_planner_documents(
    paths: &WorkspacePaths,
    dataset_id: &str,
    migrate: bool,
) -> Result<Option<PlannerUpdate>> {
    let store = FileStore::new(paths.state_dir.join("planner"));
    let mut documents = stored_documents(&store)?;
    documents.retain(|document| {
        let made_on = document.value["base"]["dataset_id"].as_str();
        made_on.is_none_or(|made_on| made_on.is_empty() || made_on == dataset_id)
    });
    if documents.is_empty() {
        return Ok(None);
    }
    let manifest = read_dataset_manifest(paths, dataset_id)?;
    let bundle = manifest.topology_bundle.as_ref();
    let bundle = bundle.context("the dataset has no topology")?;
    let topology = read_topology_bundle(&bundle.path)?;
    let uses_names = |document: &netweevil_scenario::bundle::StoredDocument| {
        document.value.to_string().contains("\"names\"")
    };
    let names = manifest
        .edge_name_bundle
        .as_ref()
        .filter(|_| documents.iter().any(uses_names))
        .map(|bundle| read_edge_name_bundle(&bundle.path))
        .transpose()?;
    let sites = SiteCatalog::new(paths.clone());
    let unknown = |site: &str, operations: &[_]| {
        unknown_elements(&sites, site, operations)
            .map_err(|error| ScenarioError::invalid(error.into_parts().1))
    };
    let base = Base {
        dataset_id,
        topology_id: &bundle.bundle_id.0,
        topology: &topology,
        names: names.as_ref().map(|names| names.names.as_slice()),
        unknown_elements: Some(&unknown),
        transit: None,
    };
    let report = check(&documents, base, migrate)?;
    let saved = if migrate {
        let options = SaveOptions {
            comment: Some(format!("Migrated to {}", report.topology)),
            created_at: now_rfc3339().ok(),
            ..Default::default()
        };
        save_migrated(&store, &documents, &report, &options)?
    } else {
        Vec::new()
    };
    let differs = report.documents.iter().filter(|document| {
        let mut changes = document.changes.iter();
        changes.any(|change| change.status != CheckStatus::Ok)
    });
    Ok(Some(PlannerUpdate {
        status: report.status,
        checked: report.documents.len(),
        documents: differs
            .map(serde_json::to_value)
            .collect::<serde_json::Result<_>>()?,
        saved,
    }))
}

/// [`check_planner_documents`] for the result of a job that changed a
/// dataset. The job is done either way; a failed check is reported in the
/// result and does not fail it.
pub(crate) fn planner_check_result(
    paths: &WorkspacePaths,
    dataset_id: &str,
    migrate: bool,
) -> Value {
    match check_planner_documents(paths, dataset_id, migrate) {
        Ok(found) => serde_json::json!(found),
        Err(error) => serde_json::json!({ "error": format!("{error:#}") }),
    }
}
