//! The merge of service-area bands, one origin at a time.
//!
//! `merge_service_area_bands` takes the bands of every origin at once. The
//! low-memory mode cannot hold them all, so it folds each origin's bands into
//! a [`MergedBands`] as they are built and drops them. The fold holds one
//! interval per reached stretch of an edge, whatever the number of origins,
//! and gives the same bands as the one-piece merge in any order of arrival.

use super::*;

/// What the merge groups bands by: one threshold of one metric.
type BandGroupKey = (
    Option<String>,
    Option<String>,
    u64,
    ServiceAreaThresholdMetric,
);

/// The place of a segment in the input of the one-piece merge: the origin's
/// place in the request, the band's place among the origin's bands and the
/// segment's place in the band.
type SegmentRank = (usize, usize, usize);

/// A merged interval of one edge, with what decides whose values it keeps
/// when another interval joins it.
struct MergedInterval {
    /// The interval as `normalize_service_area_segments` gives it.
    interval: ReachableEdgeInterval,
    /// The end and the rank of the segment that the start values are from.
    start_end: f64,
    start_rank: SegmentRank,
    /// The start and the rank of the segment that the end values are from.
    end_start: f64,
    end_rank: SegmentRank,
}

impl MergedInterval {
    fn of(segment: ReachableEdgeInterval, rank: SegmentRank) -> Self {
        Self {
            start_end: segment.end_fraction,
            start_rank: rank,
            end_start: segment.start_fraction,
            end_rank: rank,
            interval: segment,
        }
    }

    /// Takes in `other`, an interval of the same edge that touches this one.
    ///
    /// The one-piece merge sorts the segments by start, end and rank. A
    /// merged interval has the start values of its first segment in that
    /// order, the end values of its first segment that reaches the farthest
    /// end, and the lowest midpoint cost. Each is a smallest element, so
    /// joining two at a time gives the same values in any order.
    fn join(&mut self, other: &mut MergedInterval) {
        let other_starts = other
            .interval
            .start_fraction
            .total_cmp(&self.interval.start_fraction)
            .then_with(|| other.start_end.total_cmp(&self.start_end))
            .then_with(|| other.start_rank.cmp(&self.start_rank))
            .is_lt();
        let other_ends = if other.interval.end_fraction > self.interval.end_fraction {
            true
        } else if self.interval.end_fraction > other.interval.end_fraction {
            false
        } else {
            other
                .end_start
                .total_cmp(&self.end_start)
                .then_with(|| {
                    other
                        .interval
                        .end_fraction
                        .total_cmp(&self.interval.end_fraction)
                })
                .then_with(|| other.end_rank.cmp(&self.end_rank))
                .is_lt()
        };
        self.interval.midpoint_cost = self
            .interval
            .midpoint_cost
            .min(other.interval.midpoint_cost);
        if other_starts {
            self.interval.start_fraction = other.interval.start_fraction;
            self.interval.start_cost = other.interval.start_cost;
            self.interval.start_components = std::mem::take(&mut other.interval.start_components);
            self.start_end = other.start_end;
            self.start_rank = other.start_rank;
        }
        if other_ends {
            self.interval.end_fraction = other.interval.end_fraction;
            self.interval.end_cost = other.interval.end_cost;
            self.interval.end_components = std::mem::take(&mut other.interval.end_components);
            self.end_start = other.end_start;
            self.end_rank = other.end_rank;
        }
    }
}

/// The union of one threshold's bands over the origins added so far.
struct MergedBand {
    /// The id of the first origin added, and whether another id followed.
    origin_id: String,
    multiple_origins: bool,
    fallback_used: bool,
    /// The hop distance of the first band in request order that has one,
    /// with that band's place.
    origin_hop_distance_m: Option<((usize, usize), f64)>,
    threshold_id: Option<String>,
    band_start_limit: Option<f64>,
    threshold_limit: f64,
    threshold_metric: ServiceAreaThresholdMetric,
    /// The merged intervals of each reached edge, in order of their start.
    edges: FxHashMap<usize, Vec<MergedInterval>>,
}

/// The merged bands of a request, built from the bands of one origin at a
/// time.
#[derive(Default)]
pub(super) struct MergedBands {
    groups: BTreeMap<BandGroupKey, MergedBand>,
}

impl MergedBands {
    /// Adds the bands of the origin at `origin_index` of the request.
    pub(super) fn add(&mut self, origin_index: usize, bands: Vec<ServiceAreaOriginBand>) {
        for (band_index, band) in bands.into_iter().enumerate() {
            let key = (
                band.threshold_id.clone(),
                band.band_start_limit
                    .map(f64::to_bits)
                    .map(|bits| bits.to_string()),
                band.threshold_limit.to_bits(),
                band.threshold_metric,
            );
            let group = self.groups.entry(key).or_insert_with(|| MergedBand {
                origin_id: band.origin_id.clone(),
                multiple_origins: false,
                fallback_used: false,
                origin_hop_distance_m: None,
                threshold_id: band.threshold_id.clone(),
                band_start_limit: band.band_start_limit,
                threshold_limit: band.threshold_limit,
                threshold_metric: band.threshold_metric,
                edges: FxHashMap::default(),
            });
            if !group.multiple_origins && group.origin_id != band.origin_id {
                // A union of several origins has no component vectors, so
                // none are kept from here on.
                group.multiple_origins = true;
                for merged in group.edges.values_mut().flatten() {
                    merged.interval.start_components.clear();
                    merged.interval.end_components.clear();
                }
            }
            group.fallback_used |= band.fallback_used;
            let band_rank = (origin_index, band_index);
            if let Some(distance) = band.origin_hop_distance_m
                && group
                    .origin_hop_distance_m
                    .is_none_or(|(rank, _)| band_rank < rank)
            {
                group.origin_hop_distance_m = Some((band_rank, distance));
            }
            for (segment_index, mut segment) in band.segments.into_iter().enumerate() {
                if group.multiple_origins {
                    segment.start_components.clear();
                    segment.end_components.clear();
                }
                let rank = (origin_index, band_index, segment_index);
                let intervals = group.edges.entry(segment.edge_index).or_default();
                intervals.push(MergedInterval::of(segment, rank));
                if intervals.len() > 1 {
                    join_touching_intervals(intervals);
                }
            }
        }
    }

    /// The merged bands, as `merge_service_area_bands` gives them for the
    /// bands that were added.
    pub(super) fn finish(self) -> Vec<ServiceAreaOriginBand> {
        self.groups
            .into_values()
            .map(|group| {
                let mut edges = group.edges.into_iter().collect::<Vec<_>>();
                edges.sort_unstable_by_key(|(edge_index, _)| *edge_index);
                let segments = edges
                    .into_iter()
                    .flat_map(|(_, intervals)| intervals)
                    .map(|merged| merged.interval)
                    .collect();
                ServiceAreaOriginBand {
                    origin_id: String::new(),
                    facilities_reachable: None,
                    origin_component_id: None,
                    fallback_used: group.fallback_used,
                    origin_hop_distance_m: group
                        .origin_hop_distance_m
                        .map(|(_, distance)| distance),
                    threshold_id: group.threshold_id,
                    band_start_limit: group.band_start_limit,
                    threshold_limit: group.threshold_limit,
                    threshold_metric: group.threshold_metric,
                    segments,
                }
            })
            .collect()
    }
}

/// Joins the intervals of one edge that touch, with the rule of
/// `normalize_service_area_segments`: an interval joins the one before it
/// when it starts no later than that one ends. Merged intervals stand for
/// all their segments here, which gives the same groups as a pass over the
/// segments themselves.
fn join_touching_intervals(intervals: &mut Vec<MergedInterval>) {
    intervals.sort_by(|left, right| {
        left.interval
            .start_fraction
            .total_cmp(&right.interval.start_fraction)
    });
    intervals.dedup_by(|next, previous| {
        let touches = next.interval.start_fraction <= previous.interval.end_fraction + 1e-9;
        if touches {
            previous.join(next);
        }
        touches
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small repeatable generator, so the test needs no random crate.
    struct Sequence(u64);

    impl Sequence {
        fn next(&mut self, below: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) % below
        }
    }

    /// Fractions that give equal starts, equal ends and gaps on both sides
    /// of the join tolerance.
    const FRACTIONS: [f64; 8] = [0.0, 0.25, 0.5, 0.5 + 5e-10, 0.5 + 2e-9, 0.75, 0.9, 1.0];

    fn components(value: f64) -> BTreeMap<String, f64> {
        BTreeMap::from([("time".to_string(), value)])
    }

    fn random_band(
        sequence: &mut Sequence,
        origin_id: &str,
        threshold_limit: f64,
    ) -> ServiceAreaOriginBand {
        let segments = (0..sequence.next(12))
            .map(|_| {
                let start = sequence.next(FRACTIONS.len() as u64) as usize;
                let end = start + sequence.next((FRACTIONS.len() - start) as u64) as usize;
                let cost = sequence.next(5) as f64;
                ReachableEdgeInterval {
                    edge_index: sequence.next(4) as usize,
                    start_fraction: FRACTIONS[start],
                    end_fraction: FRACTIONS[end],
                    start_cost: cost,
                    end_cost: cost + sequence.next(4) as f64,
                    midpoint_cost: cost + sequence.next(3) as f64 / 2.0,
                    start_components: components(cost),
                    end_components: components(cost + 1.0),
                }
            })
            .collect();
        ServiceAreaOriginBand {
            origin_id: origin_id.to_string(),
            facilities_reachable: None,
            origin_component_id: None,
            fallback_used: sequence.next(4) == 0,
            origin_hop_distance_m: (sequence.next(3) == 0).then(|| sequence.next(50) as f64),
            threshold_id: None,
            band_start_limit: None,
            threshold_limit,
            threshold_metric: ServiceAreaThresholdMetric::TravelTimeS,
            segments,
        }
    }

    /// The bands of `origin_count` origins, two thresholds each, in request
    /// order.
    fn random_bands(seed: u64, origin_count: usize) -> Vec<Vec<ServiceAreaOriginBand>> {
        let mut sequence = Sequence(seed);
        (0..origin_count)
            .map(|origin| {
                let origin_id = format!("origin-{origin}");
                [300.0, 600.0]
                    .into_iter()
                    .map(|limit| random_band(&mut sequence, &origin_id, limit))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn bands_added_one_origin_at_a_time_merge_as_in_one_piece() {
        for seed in 0..400 {
            for origin_count in [1, 2, 7] {
                let by_origin = random_bands(seed, origin_count);
                let expected = merge_service_area_bands(by_origin.concat());

                // The origins arrive in another order than the request's.
                let mut arrival = (0..origin_count).collect::<Vec<_>>();
                let mut sequence = Sequence(seed ^ 0x5eed);
                for index in (1..origin_count).rev() {
                    arrival.swap(index, sequence.next(index as u64 + 1) as usize);
                }
                let mut merged = MergedBands::default();
                for origin in arrival {
                    merged.add(origin, by_origin[origin].clone());
                }

                assert_eq!(
                    format!("{:?}", merged.finish()),
                    format!("{expected:?}"),
                    "seed {seed}, {origin_count} origins"
                );
            }
        }
    }

    #[test]
    fn no_bands_merge_to_no_bands() {
        assert!(MergedBands::default().finish().is_empty());
        assert!(merge_service_area_bands(Vec::new()).is_empty());
    }
}
