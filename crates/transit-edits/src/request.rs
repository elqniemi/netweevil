//! The edits that a request names or carries.

use anyhow::{Context, Result};
use netweevil_transit_network::{EditSource, EditUse, FeedSelection};

use crate::apply::EditLayer;
use crate::document::TransitEdit;
use crate::store::EditStore;

/// An edit of a request with its document.
#[derive(Debug, Clone, PartialEq)]
pub struct ChosenEdit {
    pub edit: TransitEdit,
    pub variant: Option<String>,
}

impl ChosenEdit {
    pub fn layer(&self) -> EditLayer<'_> {
        EditLayer {
            edit: &self.edit,
            variant: self.variant.as_deref(),
        }
    }
}

/// The stack for [`apply`](crate::apply()), the first edit lowest.
pub fn layers(edits: &[ChosenEdit]) -> Vec<EditLayer<'_>> {
    edits.iter().map(ChosenEdit::layer).collect()
}

/// A request names an edit that is not stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownEdit {
    pub edit_id: String,
    pub version: Option<u32>,
}

impl std::fmt::Display for UnknownEdit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.version {
            Some(version) => write!(
                formatter,
                "edit '{}' has no version {version}",
                self.edit_id
            ),
            None => write!(formatter, "there is no edit '{}'", self.edit_id),
        }
    }
}

impl std::error::Error for UnknownEdit {}

impl EditStore {
    /// Reads the edits of a request, and checks that their variants exist.
    pub fn choose(&self, uses: &[EditUse]) -> Result<Vec<ChosenEdit>> {
        uses.iter()
            .enumerate()
            .map(|(index, chosen)| {
                let edit = match &chosen.source {
                    EditSource::Stored { edit_id, version } => {
                        self.get(edit_id, *version)?.ok_or_else(|| UnknownEdit {
                            edit_id: edit_id.clone(),
                            version: *version,
                        })?
                    }
                    EditSource::Inline(document) => TransitEdit::from_value(document)
                        .with_context(|| format!("edit {} of the request", index + 1))?,
                };
                edit.chosen_variant(chosen.variant.as_deref())?;
                Ok(ChosenEdit {
                    edit,
                    variant: chosen.variant.clone(),
                })
            })
            .collect()
    }
}

/// The feeds of a request that names edits and no feed: those that the first
/// edit with a base was made for.
pub fn unchosen_feeds(selection: &FeedSelection, edits: &[ChosenEdit]) -> Option<FeedSelection> {
    let named = selection.feed_id.is_some()
        || !selection.feed_ids.is_empty()
        || selection.feed_set.is_some();
    if named {
        return None;
    }
    let base = edits
        .iter()
        .map(|chosen| &chosen.edit.base)
        .find(|base| base.feed_set.is_some() || !base.feed_ids.is_empty())?;
    let mut selection = selection.clone();
    if base.feed_set.is_some() {
        selection.feed_set.clone_from(&base.feed_set);
    } else {
        selection.feed_ids.clone_from(&base.feed_ids);
    }
    Some(selection)
}
