//! Keeps prepared edits, so that a request with an edit that was used before
//! costs what a request without one costs.

use std::sync::{Arc, Mutex, MutexGuard, Weak};

use anyhow::Result;
use netweevil_transit::PreparedTransitRouter;

use crate::apply::{EditLayer, EditedFeed, apply_to};
use crate::index::{FeedIndex, IndexData};
use crate::report::{EditBrief, EditReport};
use crate::running::PathFinder;

/// Stacks of edits that stay prepared.
const PREPARED: usize = 16;

/// A stack of edits on the feeds of a request, ready for searches.
pub struct PreparedEdits {
    /// In the order in which the feeds were given.
    pub feeds: Vec<EditedFeed>,
    pub report: EditReport,
    /// What the result of a request says about its edits.
    pub brief: EditBrief,
}

struct Entry {
    key: String,
    routers: Vec<Weak<PreparedTransitRouter>>,
    edits: Arc<PreparedEdits>,
}

/// Prepared stacks of edits by their documents and the loaded feeds. An edit
/// on a feed that was imported again is prepared again.
#[derive(Default)]
pub struct EditCache {
    indexes: Mutex<Vec<(Weak<PreparedTransitRouter>, Arc<IndexData>)>>,
    prepared: Mutex<Vec<Entry>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn is_for(known: &Weak<PreparedTransitRouter>, router: &Arc<PreparedTransitRouter>) -> bool {
    std::ptr::eq(known.as_ptr(), Arc::as_ptr(router))
}

impl EditCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets the prepared edits, whose ways can be others now.
    pub(crate) fn clear(&self) {
        locked(&self.prepared).clear();
    }

    pub(crate) fn index(&self, router: &Arc<PreparedTransitRouter>) -> Result<FeedIndex> {
        let known = {
            let mut indexes = locked(&self.indexes);
            indexes.retain(|(known, _)| known.strong_count() > 0);
            let known = indexes.iter().find(|(known, _)| is_for(known, router));
            known.map(|(_, data)| Arc::clone(data))
        };
        if let Some(data) = known {
            return Ok(FeedIndex {
                router: Arc::clone(router),
                data,
            });
        }
        let index = FeedIndex::new(router)?;
        let entry = (Arc::downgrade(router), Arc::clone(&index.data));
        locked(&self.indexes).push(entry);
        Ok(index)
    }

    /// Applies the edits without keeping the result, for reports and exports.
    pub fn apply(
        &self,
        layers: &[EditLayer<'_>],
        routers: &[Arc<PreparedTransitRouter>],
        finder: Option<&dyn PathFinder>,
    ) -> Result<crate::EditedFeeds> {
        let indexes = routers.iter().map(|router| self.index(router));
        apply_to(layers, indexes.collect::<Result<_>>()?, finder)
    }

    /// The overlays of a stack of edits. `network` names the street dataset
    /// that `finder` uses: the ways of a line can be others on another one.
    pub fn prepare(
        &self,
        layers: &[EditLayer<'_>],
        routers: &[Arc<PreparedTransitRouter>],
        network: &str,
        finder: Option<&dyn PathFinder>,
    ) -> Result<Arc<PreparedEdits>> {
        let documents = layers.iter().map(|layer| (layer.edit, layer.variant));
        let key = serde_json::to_string(&(network, documents.collect::<Vec<_>>()))?;
        {
            let mut prepared = locked(&self.prepared);
            prepared.retain(|entry| entry.routers.iter().all(|router| router.strong_count() > 0));
            let known = prepared.iter().position(|entry| {
                entry.routers.len() == routers.len()
                    && entry.routers.iter().zip(routers).all(|(a, b)| is_for(a, b))
                    && entry.key == key
            });
            if let Some(known) = known {
                let entry = prepared.remove(known);
                let edits = Arc::clone(&entry.edits);
                prepared.push(entry);
                return Ok(edits);
            }
        }
        let mut edited = self.apply(layers, routers, finder)?;
        let feeds = edited.overlays()?;
        let edits = Arc::new(PreparedEdits {
            feeds,
            brief: edited.report.brief(),
            report: edited.report,
        });
        let mut prepared = locked(&self.prepared);
        if prepared.len() >= PREPARED {
            prepared.remove(0);
        }
        prepared.push(Entry {
            key,
            routers: routers.iter().map(Arc::downgrade).collect(),
            edits: Arc::clone(&edits),
        });
        Ok(edits)
    }
}
