//! Travel matrices over the solver's nodes.

use rayon::prelude::*;

use super::{ProfileData, SliceData, UNREACHABLE};
use crate::model::VrpProblem;

/// Expands the location matrices of every profile to node matrices, with
/// unreachable legs capped. Also returns whether all distances are
/// symmetric and whether any profile has time slices.
pub(super) fn expand_profiles(
    request: &VrpProblem,
    node_location: &[Option<usize>],
    n_locations: usize,
) -> (Vec<ProfileData>, bool, bool) {
    let n_nodes = node_location.len();
    let mut symmetric = true;
    let mut sliced = false;
    let mut profiles = Vec::with_capacity(request.profiles.len());
    for profile in &request.profiles {
        let expand = |values: &[f64]| -> Vec<f64> {
            let mut result = vec![0.0; n_nodes * n_nodes];
            result
                .par_chunks_mut(n_nodes)
                .enumerate()
                .for_each(|(from, row)| {
                    let Some(from_location) = node_location[from] else {
                        return;
                    };
                    for (to, slot) in row.iter_mut().enumerate() {
                        if let Some(to_location) = node_location[to] {
                            let value = values[from_location * n_locations + to_location];
                            *slot = if value.is_finite() && value >= 0.0 {
                                value.min(UNREACHABLE)
                            } else {
                                UNREACHABLE
                            };
                        }
                    }
                });
            result
        };
        let dist = expand(&profile.distances.values);
        let base_dur = expand(&profile.durations.values);
        let mut slices = Vec::new();
        // Without slices the base durations are the durations: no copy.
        let (mut dur, base_dur) = if profile.time_slices.is_empty() {
            (base_dur, Vec::new())
        } else {
            (base_dur.clone(), base_dur)
        };
        for slice in &profile.time_slices {
            let values = match (&slice.durations, slice.duration_factor) {
                (Some(matrix), _) => expand(&matrix.values),
                (None, factor) => {
                    let factor = factor.unwrap_or(1.0);
                    base_dur
                        .iter()
                        .map(|value| (value * factor).min(UNREACHABLE))
                        .collect()
                }
            };
            for (low, value) in dur.iter_mut().zip(&values) {
                *low = low.min(*value);
            }
            slices.push(SliceData {
                start: slice.start,
                dur: values,
            });
        }
        slices.sort_by(|a, b| a.start.total_cmp(&b.start));
        sliced |= !slices.is_empty();
        if symmetric {
            symmetric = (0..n_locations).all(|from| {
                (from + 1..n_locations).all(|to| {
                    profile.distances.values[from * n_locations + to]
                        == profile.distances.values[to * n_locations + from]
                })
            });
        }
        profiles.push(ProfileData {
            dist,
            dur,
            base_dur,
            slices,
        });
    }
    (profiles, symmetric, sliced)
}
