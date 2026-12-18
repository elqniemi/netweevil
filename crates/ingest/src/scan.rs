use netweevil_core::{
    AccessMask, EDGE_FLAG_BRIDGE, EDGE_FLAG_TUNNEL, FeatureAttributeTable, HighwayClass,
    NO_FEATURE_ROW, RoadClass, SmoothnessClass, SurfaceClass, TemporalRule, TemporalRuleSet,
    VehicleRestriction,
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use crate::access::{ConditionalCounts, classify_way_access};
use crate::admin::AdminBoundary;
use crate::classify::{
    classify_smoothness, classify_speed_and_lanes, classify_surface, classify_toll, classify_way,
    conditional_speed_rules, parse_duration_from_tags, tag,
};
use crate::guidance::{JunctionNodeTags, WayGuidanceTags, way_guidance_tags};
use crate::pbf::IdIndex;
use crate::restrictions::TurnRestrictionCandidate;
use crate::vehicle_tags::way_vehicle_restrictions;

/// One routable source way after classification. OSM sources persist these
/// records in the dataset's source snapshot, so every field is serialized.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct PendingWay {
    pub(crate) osm_way_id: i64,
    pub(crate) node_ids: Vec<i64>,
    pub(crate) road_class: RoadClass,
    pub(crate) highway: HighwayClass,
    pub(crate) duration_s: Option<f64>,
    pub(crate) surface: SurfaceClass,
    pub(crate) smoothness: SmoothnessClass,
    pub(crate) forward_access_mask: AccessMask,
    pub(crate) reverse_access_mask: AccessMask,
    pub(crate) forward_destination_only: AccessMask,
    pub(crate) reverse_destination_only: AccessMask,
    pub(crate) forward_conditional_access: AccessMask,
    pub(crate) reverse_conditional_access: AccessMask,
    pub(crate) is_toll: bool,
    pub(crate) is_roundabout: bool,
    pub(crate) forward_extra_flags: u32,
    pub(crate) reverse_extra_flags: u32,
    pub(crate) forward_max_speed_kph: Option<f32>,
    pub(crate) reverse_max_speed_kph: Option<f32>,
    pub(crate) forward_lanes: Option<u8>,
    pub(crate) reverse_lanes: Option<u8>,
    pub(crate) name: Option<String>,
    /// Route number, lane and signpost tags; `None` for most ways.
    pub(crate) guidance: Option<Box<WayGuidanceTags>>,
    pub(crate) feature_row: u32,
    pub(crate) forward_temporal_rule_id: Option<u32>,
    pub(crate) reverse_temporal_rule_id: Option<u32>,
    pub(crate) vehicle_restrictions: Vec<VehicleRestriction>,
}

impl PendingWay {
    /// Whether the forward direction becomes an edge.
    pub(crate) fn has_forward_edge(&self) -> bool {
        self.forward_access_mask.0 | self.forward_conditional_access.0 != 0
    }

    pub(crate) fn has_reverse_edge(&self) -> bool {
        self.reverse_access_mask.0 | self.reverse_conditional_access.0 != 0
    }
}

/// Deduplicates temporal rule sets shared by many ways and relations.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RuleSetInterner {
    sets: Vec<TemporalRuleSet>,
    lookup: FxHashMap<String, u32>,
}

impl RuleSetInterner {
    pub(crate) fn intern(&mut self, set: TemporalRuleSet) -> u32 {
        let key = serde_json::to_string(&set).expect("rule sets serialize");
        *self.lookup.entry(key).or_insert_with(|| {
            self.sets.push(set);
            (self.sets.len() - 1) as u32
        })
    }

    /// Interns `rules` unless empty.
    pub(crate) fn intern_rules(&mut self, rules: Vec<TemporalRule>) -> Option<u32> {
        (!rules.is_empty()).then(|| self.intern(TemporalRuleSet { rules }))
    }

    pub(crate) fn into_sets(self) -> Vec<TemporalRuleSet> {
        self.sets
    }

    pub(crate) fn sets(&self) -> &[TemporalRuleSet] {
        &self.sets
    }
}

/// Longitude, latitude and elevation of source nodes, sorted by source node
/// id. A node's position in that order is its topology node id.
#[derive(Debug, Clone, Default)]
pub(crate) struct NodeCoords {
    ids: IdIndex,
    coords: Vec<(f64, f64, f64)>,
}

impl NodeCoords {
    /// Coordinates of nodes with sorted, unique `ids`.
    pub(crate) fn from_sorted(ids: Vec<i64>, coords: Vec<(f64, f64, f64)>) -> Self {
        assert_eq!(ids.len(), coords.len(), "one coordinate per node id");
        Self {
            ids: IdIndex::from_sorted(ids),
            coords,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.coords.len()
    }

    pub(crate) fn coords_mut(&mut self) -> &mut [(f64, f64, f64)] {
        &mut self.coords
    }

    pub(crate) fn get(&self, id: &i64) -> Option<&(f64, f64, f64)> {
        self.ids
            .position(*id)
            .map(|position| &self.coords[position])
    }

    /// Position of `id` in the sorted node order.
    pub(crate) fn position(&self, id: i64) -> Option<usize> {
        self.ids.position(id)
    }

    pub(crate) fn get_mut(&mut self, id: &i64) -> Option<&mut (f64, f64, f64)> {
        self.ids
            .position(*id)
            .map(|position| &mut self.coords[position])
    }

    pub(crate) fn contains_key(&self, id: &i64) -> bool {
        self.ids.contains(*id)
    }

    pub(crate) fn values(&self) -> std::slice::Iter<'_, (f64, f64, f64)> {
        self.coords.iter()
    }

    /// Splits into the id index and the coordinates.
    pub(crate) fn into_parts(self) -> (IdIndex, Vec<(f64, f64, f64)>) {
        (self.ids, self.coords)
    }
}

impl std::ops::Index<&i64> for NodeCoords {
    type Output = (f64, f64, f64);

    fn index(&self, id: &i64) -> &Self::Output {
        self.get(id).expect("node has coordinates")
    }
}

/// Collects coordinates in any order; a repeated id keeps its last value.
impl FromIterator<(i64, (f64, f64, f64))> for NodeCoords {
    fn from_iter<I: IntoIterator<Item = (i64, (f64, f64, f64))>>(iter: I) -> Self {
        let mut pairs = iter.into_iter().collect::<Vec<_>>();
        pairs.sort_by_key(|(id, _)| *id);
        let mut ids = Vec::with_capacity(pairs.len());
        let mut coords: Vec<(f64, f64, f64)> = Vec::with_capacity(pairs.len());
        for (id, coord) in pairs {
            if ids.last() == Some(&id) {
                *coords.last_mut().expect("coords follow ids") = coord;
            } else {
                ids.push(id);
                coords.push(coord);
            }
        }
        Self::from_sorted(ids, coords)
    }
}

/// Source-agnostic scan result consumed by the topology build. The OSM and
/// Overture scanners both produce this shape; ids are OSM object ids for PBF
/// sources and synthetic ids for Overture sources.
#[derive(Debug, Default)]
pub(crate) struct ScanOutput {
    pub(crate) pending_ways: Vec<PendingWay>,
    pub(crate) restriction_candidates: Vec<TurnRestrictionCandidate>,
    /// Longitude, latitude and elevation in metres. Sources without
    /// elevation data explicitly use zero; `NaN` is reserved for readers
    /// that need to represent an unknown source value.
    pub(crate) node_coords: NodeCoords,
    pub(crate) traffic_signal_nodes: FxHashSet<i64>,
    /// Guidance tags of motorway-junction nodes, keyed by source node id.
    pub(crate) junction_nodes: FxHashMap<i64, JunctionNodeTags>,
    pub(crate) counts: ObjectCounts,
    pub(crate) feature_attributes: FeatureAttributeTable,
    pub(crate) temporal_rule_sets: Vec<TemporalRuleSet>,
    /// Ways (by `osm_way_id`) on bridges or in tunnels, whose nodes do not
    /// sit on the terrain.
    pub(crate) structure_ways: FxHashSet<i64>,
    /// Admin boundaries assembled from the source extract.
    pub(crate) admin_boundaries: Vec<AdminBoundary>,
    /// Admin relations in the extract that could not be assembled.
    pub(crate) incomplete_admin_relations: Vec<i64>,
}

/// Whether OSM tags put a way on a bridge or in a tunnel. Building passages
/// run at ground level.
pub(crate) fn is_structure_way(tags: &osmpbfreader::Tags) -> bool {
    structure_flags(tags) != 0
}

/// The edge flags of a way on a bridge ([`EDGE_FLAG_BRIDGE`]) or in a tunnel
/// ([`EDGE_FLAG_TUNNEL`]); zero for other ways.
pub(crate) fn structure_flags(tags: &osmpbfreader::Tags) -> u32 {
    let value = |key: &str| tags.get(key).map(|value| value.as_str());
    if value("bridge").is_some_and(|bridge| bridge != "no") {
        EDGE_FLAG_BRIDGE
    } else if value("tunnel").is_some_and(|tunnel| tunnel != "no" && tunnel != "building_passage") {
        EDGE_FLAG_TUNNEL
    } else {
        0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct ObjectCounts {
    pub(crate) nodes: u64,
    pub(crate) ways: u64,
    pub(crate) relations: u64,
}

/// Classifies one routable way's tags into a pending way.
pub(crate) fn pending_osm_way(
    osm_way_id: i64,
    node_ids: Vec<i64>,
    tags: &osmpbfreader::Tags,
    rule_sets: &mut RuleSetInterner,
    conditionals: &mut ConditionalCounts,
) -> Option<PendingWay> {
    let (road_class, highway) = classify_way(tags)?;
    if node_ids.len() < 2 {
        return None;
    }
    let access = classify_way_access(tags, highway, road_class);
    let speed_lanes = classify_speed_and_lanes(tags, road_class);
    let (forward_oneway, backward_oneway) =
        oneway_directions(access.forward.access, access.reverse.access);
    let (forward_speed_rules, reverse_speed_rules, speed_counts) = conditional_speed_rules(tags);
    *conditionals += access.conditionals;
    *conditionals += speed_counts;
    let mut vehicle_restrictions = way_vehicle_restrictions(tags);
    for restriction in access.vehicle_restrictions {
        if !vehicle_restrictions.contains(&restriction) {
            vehicle_restrictions.push(restriction);
        }
    }
    let mut direction_rules = |mut rules: Vec<TemporalRule>, speed_rules: Vec<TemporalRule>| {
        rules.extend(speed_rules);
        rule_sets.intern_rules(rules)
    };
    let forward_temporal_rule_id = direction_rules(access.forward.rules, forward_speed_rules);
    let reverse_temporal_rule_id = direction_rules(access.reverse.rules, reverse_speed_rules);

    Some(PendingWay {
        osm_way_id,
        node_ids,
        road_class,
        highway,
        duration_s: parse_duration_from_tags(tags),
        surface: classify_surface(tags),
        smoothness: classify_smoothness(tags),
        forward_access_mask: access.forward.access,
        reverse_access_mask: access.reverse.access,
        forward_destination_only: access.forward.destination_only,
        reverse_destination_only: access.reverse.destination_only,
        forward_conditional_access: access.forward.conditional_access,
        reverse_conditional_access: access.reverse.conditional_access,
        is_toll: classify_toll(tags),
        is_roundabout: tag(tags, "junction") == Some("roundabout"),
        forward_extra_flags: access.forward.flags | structure_flags(tags),
        reverse_extra_flags: access.reverse.flags | structure_flags(tags),
        forward_max_speed_kph: speed_lanes.forward_max_speed_kph,
        reverse_max_speed_kph: speed_lanes.reverse_max_speed_kph,
        forward_lanes: speed_lanes.forward_lanes,
        reverse_lanes: speed_lanes.reverse_lanes,
        name: tags.get("name").map(ToString::to_string),
        guidance: way_guidance_tags(tags, forward_oneway, backward_oneway),
        feature_row: NO_FEATURE_ROW,
        forward_temporal_rule_id,
        reverse_temporal_rule_id,
        vehicle_restrictions,
    })
}

/// Whether the way is one-way forward / backward for the most capable mode
/// that may use it at all (car, then bicycle, then foot), so foot or
/// contraflow cycling on a one-way street does not make it two-way.
fn oneway_directions(forward: AccessMask, reverse: AccessMask) -> (bool, bool) {
    [AccessMask::CAR, AccessMask::BICYCLE, AccessMask::FOOT]
        .into_iter()
        .find(|&mode| forward.contains(mode) || reverse.contains(mode))
        .map_or((false, false), |mode| {
            (
                forward.contains(mode) && !reverse.contains(mode),
                reverse.contains(mode) && !forward.contains(mode),
            )
        })
}
