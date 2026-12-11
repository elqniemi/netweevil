//! Edits in a workspace: one directory for each edit, one file for each of its
//! versions. Nothing here changes an imported feed.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::document::{TransitEdit, is_id};

/// Stored versions are written one at a time.
static WRITING: Mutex<()> = Mutex::new(());

/// The directory with the edits of a workspace.
#[derive(Debug, Clone)]
pub struct EditStore {
    dir: PathBuf,
}

/// An edit without its changes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EditSummary {
    pub edit_id: String,
    pub label: String,
    pub description: String,
    /// The latest version.
    pub version: u32,
    pub versions: Vec<u32>,
    pub variants: Vec<VariantSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_variant: Option<String>,
    pub feed_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_set: Option<String>,
    pub change_count: usize,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VariantSummary {
    pub variant_id: String,
    pub label: String,
    /// Changes of the variant with the shared ones.
    pub change_count: usize,
}

/// The stored edit is another version than the one that the caller changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionConflict {
    pub edit_id: String,
    pub stored: u32,
    pub expected: u32,
}

impl std::fmt::Display for VersionConflict {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "edit '{}' is at version {}, not at version {}; read it again",
            self.edit_id, self.stored, self.expected
        )
    }
}

impl std::error::Error for VersionConflict {}

/// The result of [`EditStore::put`].
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEdit {
    pub edit: TransitEdit,
    /// False when the document is the same as the stored one.
    pub is_new_version: bool,
}

fn now() -> Result<String> {
    let now = OffsetDateTime::now_utc().replace_nanosecond(0)?;
    Ok(now.format(&Rfc3339)?)
}

impl EditStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn edit_dir(&self, edit_id: &str) -> Result<PathBuf> {
        ensure!(
            is_id(edit_id),
            "edit_id '{edit_id}' needs letters, digits, '_' and '-'"
        );
        Ok(self.dir.join(edit_id))
    }

    /// The versions of an edit, the oldest first. Empty when there is none.
    pub fn versions(&self, edit_id: &str) -> Result<Vec<u32>> {
        let dir = self.edit_dir(edit_id)?;
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error).with_context(|| format!("reading {}", dir.display())),
        };
        let mut versions = Vec::new();
        for entry in entries {
            let name = entry?.file_name();
            let number = name.to_str().and_then(|name| name.strip_suffix(".json"));
            versions.extend(number.and_then(|number| number.parse::<u32>().ok()));
        }
        versions.sort_unstable();
        Ok(versions)
    }

    /// An edit, in its latest version when `version` is absent.
    pub fn get(&self, edit_id: &str, version: Option<u32>) -> Result<Option<TransitEdit>> {
        let version = match version {
            Some(version) => version,
            None => match self.versions(edit_id)?.last() {
                Some(version) => *version,
                None => return Ok(None),
            },
        };
        let path = self.edit_dir(edit_id)?.join(format!("{version}.json"));
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        };
        let edit = TransitEdit::parse(&raw)
            .with_context(|| format!("version {version} of edit '{edit_id}'"))?;
        Ok(Some(edit))
    }

    pub fn list(&self) -> Result<Vec<EditSummary>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", self.dir.display()));
            }
        };
        let mut edits = Vec::new();
        for entry in entries {
            let name = entry?.file_name();
            let Some(edit_id) = name.to_str().filter(|name| is_id(name)) else {
                continue;
            };
            if let Some(edit) = self.get(edit_id, None)? {
                edits.push(self.summary(&edit)?);
            }
        }
        edits.sort_by(|a, b| a.edit_id.cmp(&b.edit_id));
        Ok(edits)
    }

    pub fn summary(&self, edit: &TransitEdit) -> Result<EditSummary> {
        Ok(EditSummary {
            edit_id: edit.edit_id.clone(),
            label: edit.label.clone(),
            description: edit.description.clone(),
            version: edit.version,
            versions: self.versions(&edit.edit_id)?,
            variants: edit
                .variants
                .iter()
                .map(|variant| {
                    let count = edit
                        .parts(Some(&variant.variant_id))
                        .map(|parts| parts.changes.len());
                    VariantSummary {
                        variant_id: variant.variant_id.clone(),
                        label: variant.label.clone(),
                        change_count: count.unwrap_or_default(),
                    }
                })
                .collect(),
            default_variant: edit.default_variant.clone(),
            feed_ids: edit.base.feed_ids.clone(),
            feed_set: edit.base.feed_set.clone(),
            change_count: edit.changes.len(),
            created_at: edit.created_at.clone(),
            updated_at: edit.updated_at.clone(),
        })
    }

    /// Stores an edit as its next version. A document that is the same as the
    /// stored one makes no version. With `expected` the stored version must be
    /// this one (0: the edit is new), else the error is a [`VersionConflict`].
    pub fn put(&self, mut edit: TransitEdit, expected: Option<u32>) -> Result<StoredEdit> {
        edit.validate()?;
        let dir = self.edit_dir(&edit.edit_id)?;
        let _writing = WRITING.lock().unwrap_or_else(|error| error.into_inner());
        let before = self.get(&edit.edit_id, None)?;
        let stored = before.as_ref().map_or(0, |edit| edit.version);
        if let Some(expected) = expected.filter(|expected| *expected != stored) {
            return Err(VersionConflict {
                edit_id: edit.edit_id,
                stored,
                expected,
            }
            .into());
        }
        if let Some(before) = before.filter(|before| before.content() == edit.content()) {
            return Ok(StoredEdit {
                edit: before,
                is_new_version: false,
            });
        }
        let now = now()?;
        edit.created_at = match self.get(&edit.edit_id, None)? {
            Some(before) => before.created_at,
            None => now.clone(),
        };
        edit.updated_at = now;
        edit.version = stored + 1;
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(format!("{}.json", edit.version));
        // Written beside the file and renamed, so that a reader sees all of it.
        let part = path.with_extension("part");
        fs::write(&part, serde_json::to_vec_pretty(&edit)?)
            .with_context(|| format!("writing {}", part.display()))?;
        fs::rename(&part, &path).with_context(|| format!("writing {}", path.display()))?;
        Ok(StoredEdit {
            edit,
            is_new_version: true,
        })
    }

    /// Removes an edit with all its versions. Returns whether there was one.
    pub fn delete(&self, edit_id: &str) -> Result<bool> {
        let dir = self.edit_dir(edit_id)?;
        match fs::remove_dir_all(&dir) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).with_context(|| format!("removing {}", dir.display())),
        }
    }
}
