//! Stored states of a dataset: the manifests that it had before edits were
//! applied to it. Bundles never change after they are written, so a state
//! costs one small file and keeps its bundles from being pruned.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::manifest::{CompiledProfileManifest, DatasetManifest, now_rfc3339};
use crate::{WorkspacePaths, read_dataset_manifest, read_json, write_dataset_manifest, write_json};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatasetState {
    pub state: u32,
    pub saved_at: String,
    /// Why the state was saved.
    pub reason: String,
    pub manifest: DatasetManifest,
}

impl DatasetState {
    fn topology(&self) -> Option<&str> {
        topology_of(&self.manifest)
    }
}

fn topology_of(manifest: &DatasetManifest) -> Option<&str> {
    let bundle = manifest.topology_bundle.as_ref()?;
    Some(bundle.bundle_id.0.as_str())
}

fn states_root(paths: &WorkspacePaths) -> PathBuf {
    paths.state_dir.join("dataset_states")
}

/// The saved states of a dataset, the oldest first.
pub fn dataset_states(paths: &WorkspacePaths, dataset_id: &str) -> Result<Vec<DatasetState>> {
    let directory = states_root(paths).join(dataset_id);
    if !directory.exists() {
        return Ok(Vec::new());
    }
    let mut states = crate::list_json_files(&directory)?
        .into_iter()
        .map(|path| {
            read_json::<DatasetState>(path).map(|mut state| {
                state.manifest = crate::relocated_dataset(paths, state.manifest);
                state
            })
        })
        .collect::<Result<Vec<_>>>()?;
    states.sort_by_key(|state| state.state);
    Ok(states)
}

/// The states of all datasets.
pub(crate) fn all_dataset_states(paths: &WorkspacePaths) -> Result<Vec<DatasetState>> {
    let root = states_root(paths);
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut states = Vec::new();
    for entry in fs::read_dir(&root).with_context(|| format!("reading {}", root.display()))? {
        if let Some(dataset_id) = entry?.file_name().to_str() {
            states.extend(dataset_states(paths, dataset_id)?);
        }
    }
    Ok(states)
}

/// Saves the present state of a dataset and returns its number. A state
/// that is saved already keeps its number.
pub fn save_dataset_state(paths: &WorkspacePaths, dataset_id: &str, reason: &str) -> Result<u32> {
    let manifest = read_dataset_manifest(paths, dataset_id)?;
    let states = dataset_states(paths, dataset_id)?;
    let known = states
        .iter()
        .find(|state| state.topology() == topology_of(&manifest));
    if let Some(known) = known {
        return Ok(known.state);
    }
    let number = states.last().map_or(0, |state| state.state) + 1;
    let directory = states_root(paths).join(dataset_id);
    fs::create_dir_all(&directory).with_context(|| format!("making {}", directory.display()))?;
    let state = DatasetState {
        state: number,
        saved_at: now_rfc3339()?,
        reason: reason.to_string(),
        manifest,
    };
    write_json(directory.join(format!("{number}.json")), &state)?;
    Ok(number)
}

/// Makes a saved state the present one. The state that the dataset has now
/// is saved first. Profiles compile again when the dataset is loaded.
pub fn restore_dataset_state(
    paths: &WorkspacePaths,
    dataset_id: &str,
    state: u32,
) -> Result<DatasetManifest> {
    let states = dataset_states(paths, dataset_id)?;
    let wanted = states
        .into_iter()
        .find(|known| known.state == state)
        .with_context(|| format!("dataset '{dataset_id}' has no state {state}"))?;
    let bundles = [
        &wanted.manifest.topology_bundle,
        &wanted.manifest.edge_name_bundle,
        &wanted.manifest.acceleration_bundle,
    ];
    for bundle in bundles.into_iter().flatten() {
        anyhow::ensure!(
            std::path::Path::new(&bundle.path).exists(),
            "the bundle {} of state {state} is gone",
            bundle.path
        );
    }
    save_dataset_state(
        paths,
        dataset_id,
        &format!("before state {state} came back"),
    )?;
    write_dataset_manifest(paths, &wanted.manifest)?;
    // Profiles that were compiled for the other state must not serve this
    // one. Their bundles go with `cache prune`.
    for path in crate::list_json_files(&paths.compiled_profiles_dir)? {
        if let Ok(compiled) = read_json::<CompiledProfileManifest>(&path)
            && compiled.dataset_id.0 == dataset_id
            && compiled.topology_bundle_id.as_ref().map(|id| &*id.0) != wanted.topology()
        {
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
    }
    Ok(wanted.manifest)
}

/// Forgets the saved states of a dataset that is deleted.
pub fn delete_dataset_states(paths: &WorkspacePaths, dataset_id: &str) -> Result<()> {
    let directory = states_root(paths).join(dataset_id);
    if directory.exists() {
        fs::remove_dir_all(&directory)
            .with_context(|| format!("removing {}", directory.display()))?;
    }
    Ok(())
}
