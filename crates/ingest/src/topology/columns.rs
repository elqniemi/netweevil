//! Collects the edges of a topology build straight into the per-edge
//! columns of [`TopologyEdgeLayers`], so no second, wider form of the edges
//! exists.

use netweevil_core::{
    AccessMask, DirectedEdge, EdgeProfileAttributes, HighwayClass, RoutingEdge, TopologyEdgeLayers,
};
use rustc_hash::FxHashMap;

/// Way-level edge attributes that [`DirectedEdge`] does not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct EdgeExtras {
    pub(super) highway: HighwayClass,
    pub(super) destination_only: AccessMask,
    pub(super) conditional_access: AccessMask,
}

/// Builds [`TopologyEdgeLayers`] one edge at a time.
pub(super) struct EdgeColumnsBuilder {
    layers: TopologyEdgeLayers,
    /// Distinct pairs of a profile row of the edge alone and its extras, in
    /// the order edges first use them. Until [`Self::finish`], the profile
    /// row column holds indexes into this list.
    variants: Vec<(u32, EdgeExtras)>,
    variant_lookup: FxHashMap<(u32, [u16; 3]), u32>,
    variant_index: Vec<u32>,
}

impl EdgeColumnsBuilder {
    /// A builder with room for `edge_count` edges.
    pub(super) fn with_capacity(edge_count: usize) -> Self {
        // The elevation columns stay empty until an edge climbs or descends.
        let mut layers = TopologyEdgeLayers::with_capacity(0);
        layers.routing.make_mut().reserve_exact(edge_count);
        layers.source_way_ids.make_mut().reserve_exact(edge_count);
        layers.feature_rows.make_mut().reserve_exact(edge_count);
        layers
            .source_directions
            .make_mut()
            .reserve_exact(edge_count);
        layers.name_indexes.make_mut().reserve_exact(edge_count);
        Self {
            layers,
            variants: Vec::new(),
            variant_lookup: FxHashMap::default(),
            variant_index: Vec::with_capacity(edge_count),
        }
    }

    /// Number of edges so far, which is the index of the next one.
    pub(super) fn len(&self) -> usize {
        self.layers.routing.len()
    }

    pub(super) fn push(&mut self, edge: &DirectedEdge, extras: EdgeExtras) {
        let layers = &mut self.layers;
        layers.routing.push(RoutingEdge::new(
            edge.from,
            edge.to,
            edge.length_m,
            edge.temporal_rule_id,
            edge.flags,
        ));
        layers.source_way_ids.push(edge.source_way_id);
        let level = edge.ascent_m.to_bits() == 0 && edge.descent_m.to_bits() == 0;
        if layers.ascent_m.is_empty() && !level {
            let capacity = layers.routing.make_mut().capacity();
            for column in [&mut layers.ascent_m, &mut layers.descent_m] {
                let mut column = column.make_mut();
                column.reserve_exact(capacity);
                column.resize(layers.routing.len() - 1, 0.0);
            }
        }
        if !(layers.ascent_m.is_empty() && level) {
            layers.ascent_m.push(edge.ascent_m);
            layers.descent_m.push(edge.descent_m);
        }
        layers.feature_rows.push(edge.feature_row);
        layers.source_directions.push(edge.source_direction);
        layers
            .name_indexes
            .push(edge.name_index.unwrap_or(u32::MAX));

        let row = layers.intern_profile(EdgeProfileAttributes {
            duration_s: edge.duration_s,
            road_class: edge.road_class,
            highway: HighwayClass::from_road_class(edge.road_class),
            surface: edge.surface,
            smoothness: edge.smoothness,
            access_mask: edge.access_mask,
            destination_only: AccessMask::default(),
            conditional_access: AccessMask::default(),
            is_toll: edge.is_toll,
            max_speed_kph: edge.max_speed_kph,
            lanes: edge.lanes,
        });
        let key = (
            row,
            [
                extras.highway as u16,
                extras.destination_only.0,
                extras.conditional_access.0,
            ],
        );
        let next = self.variants.len() as u32;
        let variant = *self.variant_lookup.entry(key).or_insert(next);
        if variant == next {
            self.variants.push((row, extras));
        }
        self.variant_index.push(variant);
    }

    /// The finished columns. Rows with their extras follow the rows of the
    /// edges alone, in the order edges use them.
    pub(super) fn finish(self) -> TopologyEdgeLayers {
        let Self {
            mut layers,
            variants,
            mut variant_index,
            ..
        } = self;
        let rows = variants
            .into_iter()
            .map(|(row, extras)| {
                let profile = layers.profile_rows()[row as usize];
                layers.intern_profile(EdgeProfileAttributes {
                    highway: extras.highway,
                    destination_only: extras.destination_only,
                    conditional_access: extras.conditional_access,
                    ..profile
                })
            })
            .collect::<Vec<_>>();
        for index in &mut variant_index {
            *index = rows[*index as usize];
        }
        variant_index.shrink_to_fit();
        let profile_rows = layers.profile_rows().to_vec();
        layers.set_profile_columns(profile_rows, variant_index);
        layers
    }
}
