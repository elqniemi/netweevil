//! Writes the ways of new lines into an edit, so that it gives the same
//! result without the street dataset.

use std::sync::Arc;

use anyhow::Result;
use netweevil_transit::PreparedTransitRouter;
use serde::{Deserialize, Serialize};

use crate::apply::{EditLayer, apply};
use crate::document::{ChangeAction, LineStop, TransitEdit};
use crate::report::EditIssue;
use crate::running::{PathFinder, length_m};

/// What [`TransitEdit::fill_ways`] did.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FilledWays {
    pub way_count: usize,
    pub length_m: f64,
    /// Issues of applying the edit, for example ways that were not found.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<EditIssue>,
}

impl ChangeAction {
    /// The new stops of the change, and the last part of a reroute.
    fn new_stops(&mut self) -> Option<(&mut [LineStop], Option<&mut Option<Vec<[f64; 2]>>>)> {
        Some(match self {
            Self::AddLine(line) => (&mut line.stops, None),
            Self::InsertStops(change) => (&mut change.stops, None),
            Self::ExtendLine(change) => (&mut change.stops, None),
            Self::Reroute(change) => (&mut change.stops, Some(&mut change.last_path)),
            _ => return None,
        })
    }
}

impl TransitEdit {
    /// Finds the ways that follow streets or rail, in every variant, and keeps
    /// them in the `path` of the stops. `lower` are the edits below this one.
    pub fn fill_ways(
        &mut self,
        lower: &[EditLayer<'_>],
        routers: &[Arc<PreparedTransitRouter>],
        finder: &dyn PathFinder,
    ) -> Result<FilledWays> {
        let mut variants = self
            .variants
            .iter()
            .map(|variant| Some(variant.variant_id.clone()))
            .collect::<Vec<_>>();
        if variants.is_empty() {
            variants.push(None);
        }
        let mut filled = FilledWays::default();
        for variant in variants {
            let before = self.clone();
            let mut layers = lower.to_vec();
            layers.push(EditLayer {
                edit: &before,
                variant: variant.as_deref(),
            });
            let edited = apply(&layers, routers, Some(finder))?;
            let own = edited
                .found
                .into_iter()
                .filter(|way| way.layer == lower.len());
            let mut changes = self.parts_mut(variant.as_deref());
            for way in own {
                let Some(change) = changes.get_mut(way.number) else {
                    continue;
                };
                let Some((stops, last)) = change.action.new_stops() else {
                    continue;
                };
                let place = match stops.get_mut(way.stop - 1) {
                    Some(stop) => &mut stop.path,
                    None => match last {
                        Some(last) => last,
                        None => continue,
                    },
                };
                filled.way_count += 1;
                filled.length_m += length_m(&way.points);
                *place = Some(way.points);
            }
            for issue in edited.report.issues {
                if issue.edit_id == self.edit_id && !filled.issues.contains(&issue) {
                    filled.issues.push(issue);
                }
            }
        }
        Ok(filled)
    }
}
