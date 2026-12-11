//! Puts the edits of a log into the dataset itself: as an OSM change file
//! through the update of the dataset, with the state before kept.

use std::path::PathBuf;
use std::sync::Arc;

use netweevil_core::TopologyBundle;
use netweevil_ingest::network_edit::{SourceNetwork, write_osm_change};
use netweevil_ingest::{
    DatasetImportProgress, DatasetUpdateInput, DatasetUpdateOptions, ReorderPolicy, update_dataset,
};
use netweevil_persist::manifest::DatasetManifest;
use netweevil_persist::{WorkspacePaths, save_dataset_state};
use serde::Serialize;

use super::OsmExport;
use super::log::{AppliedTo, Authorship, EditEntry, EditLog, Step};
use crate::{
    Change, ChangeKind, NetworkEditChange, Result, ScenarioError, StreetChange, StreetChanges,
    StreetContext, StreetState,
};

/// A dataset that edits apply to.
#[derive(Clone, Copy)]
pub struct EditedDataset<'a> {
    pub manifest: &'a DatasetManifest,
    pub topology: &'a Arc<TopologyBundle>,
    pub context: StreetContext<'a>,
}

impl EditedDataset<'_> {
    /// The network with a list of operations.
    pub fn evaluate(&self, operations: &[serde_json::Value], name: &str) -> Result<StreetState> {
        let kind = ChangeKind::NetworkEdit(NetworkEditChange {
            operations: operations.to_vec(),
            ..Default::default()
        });
        let key = Change {
            id: None,
            note: None,
            when: None,
            kind: kind.clone(),
        };
        let changes = StreetChanges {
            changes: vec![StreetChange {
                origin: name.to_string(),
                kind,
                when: None,
            }],
            key: key.to_value().to_string(),
            ..Default::default()
        };
        StreetState::prepare_with(self.topology, &self.context, &changes)
    }

    /// The source objects of the dataset, for change files.
    pub fn source(&self) -> Result<SourceNetwork> {
        SourceNetwork::open(self.manifest, self.topology)
            .map_err(|error| ScenarioError::invalid(format!("{error:#}")))
    }

    /// A list of operations as OSM changes.
    pub fn to_osm(&self, operations: &[serde_json::Value], name: &str) -> Result<OsmExport> {
        self.evaluate(operations, name)?
            .to_osm_changes(&self.source()?)
    }
}

#[derive(Debug, Clone, Default)]
pub struct ApplyOptions {
    pub by: Authorship,
    /// Apply also when the dataset cannot hold some of the edits.
    pub partial: bool,
    /// The version of the log that the caller saw.
    pub expected_version: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Applied {
    pub dataset_id: String,
    pub topology: String,
    /// Number of the saved state from before.
    pub state_before: u32,
    pub change_file: PathBuf,
    pub nodes: usize,
    pub ways: usize,
    pub relations: usize,
    /// Edits that the dataset does not have now.
    pub not_exported: Vec<String>,
    /// Version of the log after it.
    pub version: u32,
    pub elapsed_s: f64,
}

/// Updates the dataset with the present state of the log. The state of the
/// log is empty afterwards, because its edits are in the dataset.
pub fn apply_to_dataset(
    paths: &WorkspacePaths,
    dataset: &EditedDataset<'_>,
    log: &EditLog<'_>,
    options: &ApplyOptions,
    progress: impl FnMut(DatasetImportProgress),
) -> Result<(Applied, DatasetManifest)> {
    let latest = log.find(None)?;
    if let Some(expected) = options.expected_version
        && expected != latest.info.version
    {
        return Err(ScenarioError::Conflict(format!(
            "the edits '{}' are at version {}, not {expected}",
            log.id, latest.info.version
        )));
    }
    let state = log.state(&latest)?;
    if state.operations.is_empty() {
        return Err(ScenarioError::invalid("the edits have nothing to apply"));
    }
    let dataset_id = &dataset.manifest.dataset_id.0;
    let present = dataset.manifest.topology_bundle.as_ref();
    let present = present.map(|bundle| bundle.bundle_id.0.as_str());
    if state
        .topology
        .as_deref()
        .is_some_and(|made_on| Some(made_on) != present)
    {
        return Err(ScenarioError::Conflict(format!(
            "the edits '{}' were made on another build of dataset '{dataset_id}'; move them to \
             this one first (check with migrate)",
            log.id
        )));
    }
    let export = dataset.to_osm(&state.operations, log.id)?;
    if !options.partial && !export.not_exported.is_empty() {
        return Err(ScenarioError::invalid(format!(
            "the dataset cannot hold all edits: {}; apply with 'partial' to leave these out",
            export.not_exported.join("; ")
        )));
    }
    if export.objects.is_empty() {
        return Err(ScenarioError::invalid(
            "the edits change nothing in the dataset",
        ));
    }
    // The dataset refers to the file from now on.
    let directory = paths.state_dir.join("planner").join("changes");
    let change_file = directory.join(format!(
        "{dataset_id}-{}-{}.osc",
        log.id, latest.info.version
    ));
    std::fs::create_dir_all(&directory).map_err(ScenarioError::internal)?;
    let text = write_osm_change(&export.objects);
    std::fs::write(&change_file, text).map_err(ScenarioError::internal)?;

    let failed = |error: anyhow::Error| ScenarioError::Internal(format!("{error:#}"));
    let reason = format!("before the edits '{}@{}'", log.id, latest.info.version);
    let state_before = save_dataset_state(paths, dataset_id, &reason).map_err(failed)?;
    let update = DatasetUpdateOptions {
        dataset_id: dataset_id.clone(),
        input: DatasetUpdateInput::OsmChanges(vec![change_file.clone()]),
        reorder: ReorderPolicy::Auto {
            max_fill_growth: netweevil_ingest::DEFAULT_MAX_FILL_GROWTH,
        },
    };
    let report = update_dataset(paths, update, progress).map_err(failed)?;
    let topology = report.manifest.topology_bundle.as_ref();
    let topology = topology.map_or_else(String::new, |bundle| bundle.bundle_id.0.clone());
    let applied = AppliedTo {
        dataset_id: dataset_id.clone(),
        topology: topology.clone(),
        state_before: Some(state_before),
    };
    let step = Step::Apply {
        version: latest.info.version,
        applied,
    };
    let (entry, ()): (EditEntry, ()) = log.append(&step, None, &options.by, None, |_, _| Ok(()))?;
    let last = report.manifest.last_update.as_ref();
    let applied = Applied {
        dataset_id: dataset_id.clone(),
        topology,
        state_before,
        change_file,
        nodes: export.nodes,
        ways: export.ways,
        relations: export.relations,
        not_exported: export.not_exported,
        version: entry.info.version,
        elapsed_s: last.map_or(0.0, |update| update.elapsed_s),
    };
    Ok((applied, report.manifest))
}
