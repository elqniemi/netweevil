//! What a network editor needs from the importer: the class of a street
//! from its OSM tags, and the length and heights of a line, calculated as
//! an import calculates them. An edited network then equals one built from
//! changed source data.

mod osm;

use std::collections::BTreeMap;

pub use osm::{
    ChangedObject, Member, MemberKind, ObjectAction, ObjectData, SourceNetwork, SourceObjects,
    TagMap, read_osm_change, write_osm_change,
};

use anyhow::Result;
use netweevil_core::elevation::round_height_decimetres;
use netweevil_core::geo::{ascent_descent_meters, distance_3d_meters, haversine_meters};
use netweevil_core::{
    AccessMask, EDGE_FLAG_ROUNDABOUT, EdgeMeasures, EdgeProfileAttributes, HighwayClass,
    TemporalRule, VehicleRestriction,
};

use crate::ElevationSampler;
use crate::access::ConditionalCounts;
use crate::elevation::{SegmentElevation, segment_profile};
use crate::scan::{RuleSetInterner, is_structure_way, pending_osm_way};

/// Attributes of the edges that a street has in one direction.
#[derive(Debug, Clone)]
pub struct StreetDirection {
    /// Without `duration_s`, which belongs to the whole street.
    pub attributes: EdgeProfileAttributes,
    pub flags: u32,
    pub rules: Vec<TemporalRule>,
    pub guidance: GuidanceText,
}

/// Guidance tags of a direction, as text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct GuidanceText {
    pub reference: Option<String>,
    pub turn_lanes: Option<String>,
    pub destination: Option<String>,
    pub destination_ref: Option<String>,
    pub destination_street: Option<String>,
    pub junction_ref: Option<String>,
    pub exit_to: Option<String>,
}

/// What OSM tags say about a street.
#[derive(Debug, Clone)]
pub struct StreetClass {
    /// `None` when no mode may travel in the direction at any time.
    pub forward: Option<StreetDirection>,
    pub reverse: Option<StreetDirection>,
    pub highway: HighwayClass,
    pub name: Option<String>,
    /// Travel time of the whole street (`duration`).
    pub duration_s: Option<f64>,
    pub vehicle_restrictions: Vec<VehicleRestriction>,
    /// On a bridge or in a tunnel.
    pub structure: bool,
}

/// Classifies the tags of a street. `None` when an import would not take
/// the street into the network.
pub fn classify_street(tags: &BTreeMap<String, String>) -> Option<StreetClass> {
    let tags = osm_tags(tags);
    let mut rule_sets = RuleSetInterner::default();
    let mut counts = ConditionalCounts::default();
    let way = pending_osm_way(0, vec![0, 1], &tags, &mut rule_sets, &mut counts)?;
    let rule_sets = rule_sets.into_sets();
    let rules = |id: Option<u32>| {
        id.and_then(|id| rule_sets.get(id as usize))
            .map(|set| set.rules.clone())
            .unwrap_or_default()
    };
    let guidance = |forward: bool| {
        let Some(way) = way.guidance.as_deref() else {
            return GuidanceText::default();
        };
        let directional = if forward { &way.forward } else { &way.backward };
        GuidanceText {
            reference: way.reference.clone(),
            turn_lanes: directional.turn_lanes.clone(),
            destination: directional.destination.clone(),
            destination_ref: directional.destination_ref.clone(),
            destination_street: directional.destination_street.clone(),
            junction_ref: way.junction_ref.clone(),
            exit_to: way.exit_to.clone(),
        }
    };
    let direction = |forward: bool| {
        let pick = |a: AccessMask, b: AccessMask| if forward { a } else { b };
        let flags = if forward {
            way.forward_extra_flags
        } else {
            way.reverse_extra_flags
        };
        StreetDirection {
            attributes: EdgeProfileAttributes {
                duration_s: None,
                road_class: way.road_class,
                highway: way.highway,
                surface: way.surface,
                smoothness: way.smoothness,
                access_mask: pick(way.forward_access_mask, way.reverse_access_mask),
                destination_only: pick(way.forward_destination_only, way.reverse_destination_only),
                conditional_access: pick(
                    way.forward_conditional_access,
                    way.reverse_conditional_access,
                ),
                is_toll: way.is_toll,
                max_speed_kph: if forward {
                    way.forward_max_speed_kph
                } else {
                    way.reverse_max_speed_kph
                },
                lanes: if forward {
                    way.forward_lanes
                } else {
                    way.reverse_lanes
                },
            },
            flags: flags
                | if way.is_roundabout {
                    EDGE_FLAG_ROUNDABOUT
                } else {
                    0
                },
            rules: rules(if forward {
                way.forward_temporal_rule_id
            } else {
                way.reverse_temporal_rule_id
            }),
            guidance: guidance(forward),
        }
    };
    Some(StreetClass {
        forward: way.has_forward_edge().then(|| direction(true)),
        reverse: way.has_reverse_edge().then(|| direction(false)),
        highway: way.highway,
        name: way.name.clone(),
        duration_s: way.duration_s,
        vehicle_restrictions: way.vehicle_restrictions.clone(),
        structure: is_structure_way(&tags),
    })
}

pub(crate) fn osm_tags(tags: &BTreeMap<String, String>) -> osmpbfreader::Tags {
    let mut result = osmpbfreader::Tags::new();
    for (key, value) in tags {
        result.insert(key.as_str().into(), value.as_str().into());
    }
    result
}

/// Ground heights of a dataset that was imported with a DEM.
#[derive(Clone, Copy)]
pub struct GroundHeights<'a> {
    pub sampler: &'a ElevationSampler,
    /// Distance between samples along a ground segment, as in the import
    /// (`TopologyElevation::dem`).
    pub spacing_m: f64,
}

impl GroundHeights<'_> {
    /// Height of a node at ground level; `NaN` outside the DEM.
    pub fn node(&self, lon: f64, lat: f64) -> Result<f64> {
        Ok(self
            .sampler
            .sample(lon, lat)?
            .map_or(f64::NAN, round_height_decimetres))
    }
}

/// Length and heights of a line, and the share of the length before each
/// of its points. `points` are `(lon, lat, z)`; `structure` is a bridge or a
/// tunnel, which does not follow the ground.
pub fn measure_line(
    points: &[(f64, f64, f64)],
    heights: Option<&GroundHeights<'_>>,
    structure: bool,
) -> Result<(EdgeMeasures, Vec<f64>)> {
    let mut length_m = 0_u32;
    // Pieces that round to zero metres count together, as in a compacted
    // import.
    let mut short_m = 0.0_f64;
    let mut total = SegmentElevation::default();
    let mut shares = vec![0.0];
    let mut failure = None;
    for pair in points.windows(2) {
        let (from, to) = (pair[0], pair[1]);
        let exact_m = distance_3d_meters(from.0, from.1, from.2, to.0, to.1, to.2);
        let rounded = exact_m.round() as u32;
        length_m += rounded;
        if rounded == 0 {
            short_m += exact_m;
        }
        shares.push(f64::from(length_m) + short_m);
        let piece = match heights {
            Some(heights) => segment_profile(
                heights.spacing_m,
                |lon, lat| match heights.sampler.sample(lon, lat) {
                    Ok(height) => height,
                    Err(error) => {
                        failure.get_or_insert(error);
                        None
                    }
                },
                from,
                to,
                structure,
            ),
            None => {
                let (ascent_m, descent_m) = ascent_descent_meters(from.2, to.2);
                SegmentElevation {
                    ascent_m,
                    descent_m,
                    ..Default::default()
                }
            }
        };
        total = SegmentElevation {
            ascent_m: total.ascent_m + piece.ascent_m,
            descent_m: total.descent_m + piece.descent_m,
            max_uphill_permille: total.max_uphill_permille.max(piece.max_uphill_permille),
            max_downhill_permille: total.max_downhill_permille.max(piece.max_downhill_permille),
        };
    }
    if let Some(error) = failure {
        return Err(error);
    }
    let total_m = f64::from(length_m) + short_m;
    for share in &mut shares {
        *share = if total_m > 0.0 {
            (*share / total_m).clamp(0.0, 1.0)
        } else {
            0.0
        };
    }
    Ok((
        EdgeMeasures {
            length_m: length_m + short_m.round() as u32,
            ascent_m: total.ascent_m,
            descent_m: total.descent_m,
            max_grades_permille: (total.max_uphill_permille, total.max_downhill_permille),
        },
        shares,
    ))
}

/// Heights of the points between the two ends of a bridge or a tunnel: on
/// the straight line between the heights of the ends, by distance.
pub fn structure_heights(points: &mut [(f64, f64, f64)]) {
    let count = points.len();
    if count < 3 {
        return;
    }
    let mut along = vec![0.0];
    for pair in points.windows(2) {
        let step = haversine_meters(pair[0].0, pair[0].1, pair[1].0, pair[1].1).max(0.01);
        along.push(along[along.len() - 1] + step);
    }
    let (first, last, total) = (points[0].2, points[count - 1].2, along[count - 1]);
    for (point, along) in points[1..count - 1].iter_mut().zip(&along[1..]) {
        // The weights of the importer: the inverse distance to each end.
        let (to_first, to_last) = (1.0 / along, 1.0 / (total - along));
        point.2 =
            round_height_decimetres((first * to_first + last * to_last) / (to_first + to_last));
    }
}
