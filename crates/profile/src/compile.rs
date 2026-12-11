use netweevil_core::{
    CCH_WEIGHT_INFINITY, CCH_WEIGHT_OVERFLOW, Column, add_cch_weights, encode_cch_weight,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use rayon::prelude::*;

use anyhow::Result;
use netweevil_core::{
    COMPILED_ACCELERATION_SCHEMA_VERSION, COMPILED_PROFILE_BUNDLE_SCHEMA_VERSION, CacheBundleId,
    CompiledAcceleration, CompiledCostComponent, CompiledEdgeMetric, CompiledProfileBundle,
    CompiledTemporalProfile, CompiledTemporalRules, CompiledTurnCostConfig,
    CompiledVehicleExclusions, DatasetAccelerationBundle,
    EDGE_FLAG_TEMPORAL_MATERIALIZED_DIRECTION, NO_FEATURE_ROW, RoadClass, TemporalEffect,
    TemporalRule, TemporalRuleSet, TopologyBundle,
};

use crate::components::{ParsedCostComponent, parse_component_expression};
use crate::edge_cost::{
    RegionMatchKey, edge_traversal_cost, ensure_supported_matchers, generalized_cost,
    is_directionally_excluded, is_excluded, mode_access_bit, region_match_key,
};
use crate::progress::{
    PercentReporter, ProfileCompileProgress, ProfileCompileStage, emit_compile_progress,
};
use crate::schema::ProfileDocument;
use crate::turns::{destination_only_entry_cost, transition_turn_penalty_cost};

pub fn compile_profile_bundle(
    profile: &ProfileDocument,
    topology: &TopologyBundle,
    source_topology_bundle_id: CacheBundleId,
) -> Result<CompiledProfileBundle> {
    compile_profile_bundle_with_acceleration(profile, topology, source_topology_bundle_id, None)
}

pub fn compile_profile_bundle_with_acceleration(
    profile: &ProfileDocument,
    topology: &TopologyBundle,
    source_topology_bundle_id: CacheBundleId,
    acceleration: Option<(&DatasetAccelerationBundle, CacheBundleId)>,
) -> Result<CompiledProfileBundle> {
    compile_profile_bundle_with_acceleration_with_progress(
        profile,
        topology,
        source_topology_bundle_id,
        acceleration,
        |_| {},
    )
}

pub fn compile_profile_bundle_with_acceleration_with_progress<F>(
    profile: &ProfileDocument,
    topology: &TopologyBundle,
    source_topology_bundle_id: CacheBundleId,
    acceleration: Option<(&DatasetAccelerationBundle, CacheBundleId)>,
    progress: F,
) -> Result<CompiledProfileBundle>
where
    F: FnMut(ProfileCompileProgress),
{
    compile_profile(
        profile,
        topology,
        source_topology_bundle_id,
        acceleration,
        true,
        progress,
    )
}

/// Compiles what a profile bundle persists: the per-edge metrics and, with
/// an acceleration bundle, the hierarchy customized for generalized cost, so
/// engines load the weights instead of customizing. The travel-time and
/// distance weight sets that only service areas use are left empty and
/// customized on first use (see [`customize_service_area_metric`]).
pub fn compile_profile_metrics_with_progress<F>(
    profile: &ProfileDocument,
    topology: &TopologyBundle,
    source_topology_bundle_id: CacheBundleId,
    acceleration: Option<(&DatasetAccelerationBundle, CacheBundleId)>,
    progress: F,
) -> Result<CompiledProfileBundle>
where
    F: FnMut(ProfileCompileProgress),
{
    compile_profile(
        profile,
        topology,
        source_topology_bundle_id,
        acceleration,
        false,
        progress,
    )
}

fn compile_profile<F>(
    profile: &ProfileDocument,
    topology: &TopologyBundle,
    source_topology_bundle_id: CacheBundleId,
    acceleration: Option<(&DatasetAccelerationBundle, CacheBundleId)>,
    service_area_metrics: bool,
    mut progress: F,
) -> Result<CompiledProfileBundle>
where
    F: FnMut(ProfileCompileProgress),
{
    profile.validate()?;
    let parsed_components = profile
        .components
        .iter()
        .map(|(name, component)| {
            Ok((
                name.clone(),
                component.weight,
                parse_component_expression(&component.expression)?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let dataset_attributes = topology
        .feature_attributes
        .columns
        .iter()
        .flat_map(|column| {
            std::iter::once(netweevil_core::normalize_attribute_name(
                &column.definition.name,
            ))
            .chain(
                column
                    .definition
                    .semantic_role
                    .as_deref()
                    .map(netweevil_core::normalize_attribute_name),
            )
        })
        .collect::<BTreeSet<_>>();
    ensure_supported_matchers(
        profile,
        &dataset_attributes,
        parsed_components
            .iter()
            .flat_map(|(_, _, parsed)| parsed.attribute_keys()),
    )?;
    let attribute_match_cache = build_attribute_match_cache(profile, &parsed_components, topology);
    let mode_bit = mode_access_bit(profile.profile.mode);
    let edge_count = topology.edge_count();
    let mut edge_metrics = Vec::with_capacity(edge_count);
    let mut components = parsed_components
        .iter()
        .map(|(name, weight, parsed)| ComponentWork {
            parsed: Some(parsed.clone()),
            edge_values: Vec::with_capacity(edge_count),
            compiled: CompiledCostComponent {
                name: name.clone(),
                weight: *weight,
                edge_values: Default::default(),
                scales_with_travel_time: parsed.scales_with_travel_time(),
                overlay_name: parsed.overlay_name.clone(),
                invert_overlay: parsed.invert_overlay,
            },
        })
        .collect::<Vec<_>>();
    let mut edge_reporter = PercentReporter::starting_at_zero();
    let vehicle_excluded = vehicle_excluded_edges(profile, topology, mode_bit);
    let mut vehicle_excluded_cursor = vehicle_excluded.iter().peekable();
    let mut vehicle_exclusions = VehicleExclusionBuilder::default();
    let mut temporal_rules = TemporalRuleResolver::default();

    emit_compile_progress(
        &mut progress,
        ProfileCompileStage::CompileEdgeMetrics,
        Some(0.0),
        format!("Compiling edge metrics 0% (0/{})", edge_count),
    );

    for edge_index in 0..edge_count {
        let edge = topology.edge(edge_index);
        let length_m = traversal_length_m(topology, &edge);
        let routing_edge = topology.routing_edge(edge_index);
        let feature_row = topology.edge_feature_row(edge_index);
        let ascent_m = topology.edge_ascent_m(edge_index);
        let descent_m = topology.edge_descent_m(edge_index);
        let edge_profile = topology.edge_profile(edge_index);
        let attribute_matches = |name: &str, expected: &str| {
            if topology.regions.has_admin_areas()
                && let Some(key) = region_match_key(name)
            {
                let area = topology.edge_admin_area(edge_index);
                let value = match key {
                    RegionMatchKey::Country => area.and_then(|area| area.country()),
                    RegionMatchKey::State => area.and_then(|area| area.state_code.as_deref()),
                };
                return value.is_some_and(|value| value.eq_ignore_ascii_case(expected));
            }
            if feature_row == NO_FEATURE_ROW {
                return false;
            }
            attribute_match_cache
                .get(name)
                .and_then(|values| values.get(expected))
                .and_then(|matches| matches.get(feature_row as usize))
                .copied()
                .unwrap_or_else(|| topology.edge_attribute_matches(edge_index, name, expected))
        };
        let facility = profile.facilities.classes.iter().find_map(|(class, cost)| {
            attribute_matches(&profile.facilities.attribute, class).then_some(cost)
        });
        let vehicle_excluded = vehicle_excluded_cursor
            .next_if(|&&edge| edge as usize == edge_index)
            .is_some();
        let crosses_border = topology.edge_crosses_border(edge_index);
        // Edges the vehicle excludes are compiled like any other edge first,
        // so their metrics can be recorded for request vehicles that pass
        // them, and then made untraversable below.
        let mut metric = if !(edge.access_mask.contains(mode_bit)
            || edge_profile.conditional_access.contains(mode_bit))
            || (edge.road_class == RoadClass::Ferry && !profile.ferry.allow)
            || (crosses_border && profile.preferences.avoid_border_crossings)
            || too_steep(profile, topology, edge_index)
            || is_directionally_excluded(profile, &edge)
            || is_excluded(profile, &edge, edge_profile.highway, &attribute_matches)
        {
            for component in &mut components {
                component.edge_values.push(0.0);
            }
            CompiledEdgeMetric::ABSENT
        } else if let Some(traversal) = edge_traversal_cost(
            profile,
            &edge,
            length_m,
            edge_profile.highway,
            ascent_m,
            descent_m,
            facility,
            &attribute_matches,
        ) {
            let mut traversal = traversal;
            if crosses_border {
                traversal.travel_time_s += profile.preferences.border_crossing_time_s;
            }
            let mut values = components
                .iter()
                .map(|component| {
                    component.parsed.as_ref().map_or(0.0, |parsed| {
                        parsed.edge_value(
                            traversal.travel_time_s,
                            length_m,
                            f64::from(ascent_m),
                            f64::from(descent_m),
                            &attribute_matches,
                        )
                    })
                })
                .collect::<Vec<_>>();
            for (name, value) in &traversal.facility_components {
                let component_index = if let Some(index) = components
                    .iter()
                    .position(|component| component.compiled.name == *name)
                {
                    index
                } else {
                    components.push(ComponentWork {
                        parsed: None,
                        edge_values: vec![0.0; edge_index],
                        compiled: CompiledCostComponent {
                            name: name.clone(),
                            weight: 0.0,
                            edge_values: Default::default(),
                            scales_with_travel_time: false,
                            overlay_name: None,
                            invert_overlay: false,
                        },
                    });
                    values.push(0.0);
                    components.len() - 1
                };
                values[component_index] += *value;
            }
            let mut cost = generalized_cost(profile, &edge, length_m, traversal.travel_time_s);
            if crosses_border {
                cost += profile.preferences.border_crossing_penalty_s;
            }
            for (component, value) in components.iter_mut().zip(values) {
                component.edge_values.push(value as f32);
                let overlay_multiplier = component
                    .parsed
                    .as_ref()
                    .map_or(1.0, ParsedCostComponent::default_overlay_multiplier);
                cost += component.compiled.weight * value * overlay_multiplier;
            }
            if let Some(rule_set) = routing_edge
                .temporal_rule_id()
                .and_then(|id| topology.temporal_rule_sets.get(id as usize))
            {
                temporal_rules.resolve(edge_index, rule_set, mode_bit, |max_speed_kph| {
                    // Travel time with the conditional limit in place of the
                    // static one, through the same speed rules and policy.
                    let limited = netweevil_core::DirectedEdge {
                        max_speed_kph: Some(max_speed_kph),
                        ..edge
                    };
                    edge_traversal_cost(
                        profile,
                        &limited,
                        length_m,
                        edge_profile.highway,
                        ascent_m,
                        descent_m,
                        facility,
                        &attribute_matches,
                    )
                    .map(|limited| traversal.travel_time_s / limited.travel_time_s)
                });
            }
            CompiledEdgeMetric::new(Some(traversal.travel_time_s), Some(cost))
        } else {
            for component in &mut components {
                component.edge_values.push(0.0);
            }
            CompiledEdgeMetric::ABSENT
        };
        if vehicle_excluded
            && let (Some(travel_time_s), Some(generalized_cost)) =
                (metric.travel_time_s(), metric.generalized_cost())
        {
            vehicle_exclusions.push(edge_index, travel_time_s, generalized_cost, &mut components);
            metric = CompiledEdgeMetric::ABSENT;
        }

        edge_metrics.push(metric);

        edge_reporter.emit_if_needed(
            (edge_index + 1) as u64,
            edge_count as u64,
            ProfileCompileStage::CompileEdgeMetrics,
            &mut progress,
            |percent| {
                format!(
                    "Compiling edge metrics {:.0}% ({}/{})",
                    percent,
                    edge_index + 1,
                    edge_count
                )
            },
        );
    }

    emit_compile_progress(
        &mut progress,
        ProfileCompileStage::CompileEdgeMetrics,
        Some(100.0),
        format!(
            "Compiling edge metrics 100% ({}/{})",
            edge_count, edge_count
        ),
    );

    let turn_costs = CompiledTurnCostConfig {
        left_penalty_s: profile.turns.left_penalty_s,
        right_penalty_s: profile.turns.right_penalty_s,
        uturn_penalty_s: profile.turns.uturn_penalty_s,
        traffic_signal_penalty_s: profile.turns.traffic_signal_penalty_s,
        roundabout_entry_penalty_s: profile.turns.roundabout_entry_penalty_s,
        cost_time_weight: profile.cost.time_weight,
        destination_only_penalty_s: profile.preferences.destination_only_penalty_s,
    };
    let compiled_acceleration = acceleration.map(|(bundle, bundle_id)| {
        compile_acceleration_with_progress(
            bundle,
            bundle_id,
            topology,
            &edge_metrics,
            &turn_costs,
            mode_bit,
            service_area_metrics,
            &mut progress,
        )
    });

    emit_compile_progress(
        &mut progress,
        ProfileCompileStage::Complete,
        Some(100.0),
        format!(
            "Compiled profile '{}' into {} edge metrics",
            profile.profile.id,
            edge_metrics.len()
        ),
    );

    let vehicle = vehicle_exclusions.finish(profile.vehicle, components.len());
    Ok(CompiledProfileBundle {
        schema_version: COMPILED_PROFILE_BUNDLE_SCHEMA_VERSION,
        profile_id: profile.profile.id.clone(),
        metric_key: netweevil_core::fresh_metric_key(),
        mode: profile.profile.mode,
        turn_costs,
        components: components
            .into_iter()
            .map(|component| CompiledCostComponent {
                edge_values: netweevil_core::Column::share(component.edge_values),
                ..component.compiled
            })
            .collect(),
        temporal: CompiledTemporalProfile {
            allow_wait: profile.temporal.allow_wait,
            max_wait_s: profile.temporal.max_wait_s,
            rules: temporal_rules.finish(),
        },
        source_topology_bundle_id,
        acceleration: compiled_acceleration,
        edge_metrics: netweevil_core::Column::share(edge_metrics),
        vehicle,
        stored_routing_graph: None,
    })
}

/// Collects [`CompiledVehicleExclusions`] while edges compile. Facility
/// components may first appear after some exclusions were recorded, so
/// component values are kept sparse until the component count is final.
#[derive(Default)]
struct VehicleExclusionBuilder {
    edges: Vec<u32>,
    travel_time_s: Vec<f64>,
    generalized_cost: Vec<f64>,
    /// `(component, exclusion position, value)` for non-zero values.
    component_values: Vec<(usize, usize, f32)>,
}

impl VehicleExclusionBuilder {
    /// Records `edge_index` with its compiled metric and moves the
    /// component values just pushed for it into the table, leaving zeros.
    fn push(
        &mut self,
        edge_index: usize,
        travel_time_s: f64,
        generalized_cost: f64,
        components: &mut [ComponentWork],
    ) {
        let position = self.edges.len();
        self.edges.push(edge_index as u32);
        self.travel_time_s.push(travel_time_s);
        self.generalized_cost.push(generalized_cost);
        for (component_index, component) in components.iter_mut().enumerate() {
            let value = component
                .edge_values
                .last_mut()
                .expect("a value was pushed for this edge");
            if *value != 0.0 {
                self.component_values
                    .push((component_index, position, *value));
            }
            *value = 0.0;
        }
    }

    fn finish(
        self,
        vehicle: Option<netweevil_core::VehicleParams>,
        component_count: usize,
    ) -> CompiledVehicleExclusions {
        let mut component_values = vec![vec![0.0_f32; self.edges.len()]; component_count];
        for (component, position, value) in self.component_values {
            component_values[component][position] = value;
        }
        CompiledVehicleExclusions {
            vehicle,
            edges: self.edges,
            travel_time_s: self.travel_time_s,
            generalized_cost: self.generalized_cost,
            component_values,
        }
    }
}

/// Whether `preferences.max_grade` excludes the edge. Edges without a
/// sampled grade (datasets imported without a DEM) are never excluded.
fn too_steep(profile: &ProfileDocument, topology: &TopologyBundle, edge_index: usize) -> bool {
    let Some(max_grade) = profile.preferences.max_grade else {
        return false;
    };
    let elevation = &topology.elevation;
    match (
        elevation.edge_max_uphill_permille.get(edge_index),
        elevation.edge_max_downhill_permille.get(edge_index),
    ) {
        (Some(&uphill), Some(&downhill)) => max_grade.excludes_permille(uphill, downhill),
        _ => false,
    }
}

/// Sorted edges whose physical restrictions the profile's vehicle
/// violates.
fn vehicle_excluded_edges(
    profile: &ProfileDocument,
    topology: &TopologyBundle,
    mode_bit: u16,
) -> Vec<u32> {
    let Some(vehicle) = &profile.vehicle else {
        return Vec::new();
    };
    let table = &topology.edge_layers.vehicle_restrictions;
    table.excluded_edges(&table.excluded_restrictions(vehicle, mode_bit))
}

/// Resolves dataset edge schedules that carry posted-speed rules for one
/// profile: rules of other modes are dropped, posted-speed rules become
/// this profile's speed factors, and identical resolved sets are shared.
/// Edges without posted-speed rules keep using the dataset rule set, which
/// time-dependent searches filter by mode themselves.
#[derive(Default)]
struct TemporalRuleResolver {
    rules: CompiledTemporalRules,
    ids: HashMap<String, u32>,
}

impl TemporalRuleResolver {
    /// `limited_speed_factor(kph)` is the speed factor of the edge under a
    /// posted limit of `kph`, or `None` when the edge is impassable then.
    fn resolve(
        &mut self,
        edge_index: usize,
        rule_set: &TemporalRuleSet,
        mode_bit: u16,
        mut limited_speed_factor: impl FnMut(f32) -> Option<f64>,
    ) {
        let has_posted_speed = rule_set.rules.iter().any(|rule| {
            rule.applies_to_mode(mode_bit) && matches!(rule.effect, TemporalEffect::MaxSpeed(_))
        });
        if !has_posted_speed {
            return;
        }
        let mut resolved = Vec::with_capacity(rule_set.rules.len());
        for rule in rule_set
            .rules
            .iter()
            .filter(|rule| rule.applies_to_mode(mode_bit))
        {
            let effect = match rule.effect {
                TemporalEffect::MaxSpeed(kph) => match limited_speed_factor(kph) {
                    Some(factor) if factor.is_finite() && factor > 0.0 => {
                        let factor = factor as f32;
                        // A limit that does not change this profile's speed
                        // is not a time-varying regime.
                        if factor == 1.0 {
                            continue;
                        }
                        TemporalEffect::SpeedFactor(factor)
                    }
                    _ => continue,
                },
                effect => effect,
            };
            resolved.push(TemporalRule {
                effect,
                modes: 0,
                ..rule.clone()
            });
        }
        let set = TemporalRuleSet { rules: resolved };
        // Debug output is exact for the rules' integers and floats.
        let key = format!("{set:?}");
        let next_id = self.rules.rule_sets.len() as u32;
        let id = *self.ids.entry(key).or_insert_with(|| {
            self.rules.rule_sets.push(set);
            next_id
        });
        self.rules.edges.push(edge_index as u32);
        self.rules.edge_rule_sets.push(id);
    }

    fn finish(self) -> CompiledTemporalRules {
        self.rules
    }
}

struct ComponentWork {
    parsed: Option<ParsedCostComponent>,
    /// Per-edge values, moved into `compiled` once every edge is done.
    edge_values: Vec<f32>,
    compiled: CompiledCostComponent,
}

type AttributeMatchCache = HashMap<String, HashMap<String, Vec<bool>>>;

/// Precompute the finite set of open-attribute comparisons used by a profile.
///
/// A source feature commonly expands into several directed segment edges. A
/// direct string-key lookup for every rule on every edge would repeatedly scan
/// the attribute registry and decode the same source row millions of times on
/// multilayer datasets. Caching per feature row makes profile compilation
/// linear in directed edges after one compact feature-table pass per distinct
/// predicate.
fn build_attribute_match_cache(
    profile: &ProfileDocument,
    parsed_components: &[(String, f64, ParsedCostComponent)],
    topology: &TopologyBundle,
) -> AttributeMatchCache {
    let mut requested = BTreeMap::<String, BTreeSet<String>>::new();
    let mut add_tags = |tags: &BTreeMap<String, String>| {
        for (name, expected) in tags {
            if topology.feature_attributes.column(name).is_some() {
                requested
                    .entry(name.clone())
                    .or_default()
                    .insert(expected.clone());
            }
        }
    };
    for rule in &profile.speed_rules {
        add_tags(&rule.r#match.tags);
    }
    for rule in &profile.exclude_rules {
        add_tags(&rule.r#match.tags);
    }
    for rule in &profile.factors {
        add_tags(&rule.r#match.tags);
    }
    if topology
        .feature_attributes
        .column(&profile.facilities.attribute)
        .is_some()
    {
        requested
            .entry(profile.facilities.attribute.clone())
            .or_default()
            .extend(profile.facilities.classes.keys().cloned());
    }
    for (_, _, component) in parsed_components {
        for predicate in &component.predicates {
            if topology.feature_attributes.column(&predicate.key).is_some() {
                requested
                    .entry(predicate.key.clone())
                    .or_default()
                    .insert(predicate.expected.clone());
            }
        }
    }

    requested
        .into_iter()
        .map(|(name, expected_values)| {
            let column_index = topology
                .feature_attributes
                .column_index(&name)
                .expect("requested attribute column was checked above");
            let values = expected_values
                .into_iter()
                .map(|expected| {
                    let matches = (0..topology.feature_attributes.row_count)
                        .map(|row| {
                            topology.feature_attributes.value_matches_at(
                                row,
                                column_index,
                                &expected,
                            )
                        })
                        .collect();
                    (expected, matches)
                })
                .collect();
            (name, values)
        })
        .collect()
}

/// Customizes the dataset CCH for an already compiled profile's
/// generalized cost: the weights every accelerated route search needs.
///
/// Engines call this for metrics whose bundle carries no weights for their
/// hierarchy (derived metrics, bundles of another hierarchy). The travel-time and distance weight sets that
/// only service areas use are left empty; build them on demand with
/// [`customize_service_area_metric`]. Returns weights of the wrong length
/// (which engine preparation rejects) when the bundles do not belong
/// together.
pub fn customize_acceleration(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    acceleration: &DatasetAccelerationBundle,
    source_acceleration_bundle_id: CacheBundleId,
) -> CompiledAcceleration {
    compile_acceleration_with_progress(
        acceleration,
        source_acceleration_bundle_id,
        topology,
        &metrics.edge_metrics,
        &metrics.turn_costs,
        metrics.mode.access_bit(),
        false,
        &mut |_| {},
    )
}

/// The base arc weights of generalized-cost customization (its first
/// phase), one arc at a time: re-customizing after a few edges change only
/// needs the base weights of arcs whose transitions touch those edges.
pub struct CostBaseArcs<'a> {
    topology: &'a TopologyBundle,
    metrics: &'a CompiledProfileBundle,
    mode_bit: u16,
    /// Statically forbidden `(from, to)` turns, sorted.
    forbidden: Vec<(u32, u32)>,
}

impl<'a> CostBaseArcs<'a> {
    pub fn new(topology: &'a TopologyBundle, metrics: &'a CompiledProfileBundle) -> Self {
        let mode_bit = metrics.mode.access_bit();
        let mut forbidden = topology
            .turn_restrictions
            .iter()
            .filter(|restriction| {
                restriction.mode_mask.contains(mode_bit)
                    && restriction.applies_statically()
                    && restriction.edge_path.len() == 2
            })
            .map(|restriction| (restriction.edge_path[0].0, restriction.edge_path[1].0))
            .collect::<Vec<_>>();
        forbidden.sort_unstable();
        forbidden.dedup();
        Self {
            topology,
            metrics,
            mode_bit,
            forbidden,
        }
    }

    fn usable(&self, edge_index: usize) -> bool {
        self.metrics.edge_metrics[edge_index]
            .generalized_cost()
            .is_some()
            && is_statically_usable(self.topology, edge_index, self.mode_bit)
    }

    /// The encoded base weight [`customize_acceleration`] gives the
    /// hierarchy arc `tail -> head`: the minimum over the transitions from
    /// `tail` to `head` it maps onto that arc, or `CCH_WEIGHT_INFINITY`.
    pub fn base_weight(&self, tail: usize, head: usize) -> u32 {
        let edge_count = self.topology.edge_count();
        if tail == head || head >= edge_count || !self.usable(tail) || !self.usable(head) {
            return CCH_WEIGHT_INFINITY;
        }
        if self
            .forbidden
            .binary_search(&(tail as u32, head as u32))
            .is_ok()
        {
            return CCH_WEIGHT_INFINITY;
        }
        let transitions = &self.topology.edge_based_topology;
        let cost = cost_base_weight(
            self.topology,
            &self.metrics.edge_metrics,
            &self.metrics.turn_costs,
            self.mode_bit,
        );
        transitions.edge_transition_edges[transitions.edge_transition_first_out[tail] as usize
            ..transitions.edge_transition_first_out[tail + 1] as usize]
            .iter()
            .filter(|&&next| next as usize == head)
            .map(|_| cost(tail, head))
            .filter(|weight| weight.is_finite())
            .map(encode_cch_weight)
            .min()
            .unwrap_or(CCH_WEIGHT_INFINITY)
    }
}

/// Service-area metric whose CCH weights can be customized on demand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceAreaMetric {
    /// Seconds including time-based turn penalties.
    TravelTime,
    /// Metres, without turn costs.
    Distance,
}

/// Upward and downward arc weights of one service-area metric, or `None`
/// when the bundles do not belong together or a weight overflows (callers
/// then search with plain Dijkstra).
pub fn customize_service_area_metric(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    acceleration: &DatasetAccelerationBundle,
    metric: ServiceAreaMetric,
) -> Option<(Vec<u32>, Vec<u32>)> {
    let edge_metrics = &metrics.edge_metrics;
    if !customization_shapes_match(acceleration, topology, edge_metrics) {
        return None;
    }
    let context = CustomizationContext::new(
        acceleration,
        topology,
        edge_metrics,
        metrics.mode.access_bit(),
    );
    let weights = match metric {
        ServiceAreaMetric::TravelTime => context.customize(
            topology,
            time_base_weight(topology, edge_metrics, &metrics.turn_costs),
            |_| {},
        ),
        ServiceAreaMetric::Distance => {
            context.customize(topology, distance_base_weight(topology), |_| {})
        }
    };
    representable(weights)
}

fn customization_shapes_match(
    bundle: &DatasetAccelerationBundle,
    topology: &TopologyBundle,
    edge_metrics: &[CompiledEdgeMetric],
) -> bool {
    let edge_count = topology.edge_count();
    bundle.validate().is_ok()
        && bundle.state_count() == edge_count
        && edge_metrics.len() == edge_count
        && topology.edge_based_topology.edge_transition_first_out.len() == edge_count + 1
}

fn turn_penalty(
    topology: &TopologyBundle,
    turns: &CompiledTurnCostConfig,
    edge_index: usize,
    next_index: usize,
    time_weight: f64,
) -> f64 {
    transition_turn_penalty_cost(
        topology,
        edge_index,
        next_index,
        turns.left_penalty_s,
        turns.right_penalty_s,
        turns.uturn_penalty_s,
        turns.traffic_signal_penalty_s,
        turns.roundabout_entry_penalty_s,
        time_weight,
    )
}

fn cost_base_weight<'a>(
    topology: &'a TopologyBundle,
    edge_metrics: &'a [CompiledEdgeMetric],
    turns: &'a CompiledTurnCostConfig,
    mode_bit: u16,
) -> impl Fn(usize, usize) -> f64 + Sync + 'a {
    move |edge_index, next_index| {
        edge_metrics[next_index]
            .generalized_cost()
            .map_or(f64::INFINITY, |cost| {
                cost + turn_penalty(
                    topology,
                    turns,
                    edge_index,
                    next_index,
                    turns.cost_time_weight,
                ) + destination_only_entry_cost(topology, turns, mode_bit, edge_index, next_index)
            })
    }
}

fn time_base_weight<'a>(
    topology: &'a TopologyBundle,
    edge_metrics: &'a [CompiledEdgeMetric],
    turns: &'a CompiledTurnCostConfig,
) -> impl Fn(usize, usize) -> f64 + Sync + 'a {
    move |edge_index, next_index| {
        edge_metrics[next_index]
            .travel_time_s()
            .map_or(f64::INFINITY, |time| {
                time + turn_penalty(topology, turns, edge_index, next_index, 1.0)
            })
    }
}

fn distance_base_weight(topology: &TopologyBundle) -> impl Fn(usize, usize) -> f64 + Sync + '_ {
    move |_edge_index, next_index| f64::from(topology.routing_edge(next_index).length_m)
}

/// Per-metric weight sets fall back to Dijkstra when any arc overflows.
fn representable(weights: MetricWeights) -> Option<(Vec<u32>, Vec<u32>)> {
    (!weights.upward.contains(&CCH_WEIGHT_OVERFLOW)
        && !weights.downward.contains(&CCH_WEIGHT_OVERFLOW))
    .then_some((weights.upward, weights.downward))
}

/// Arc-aligned weights of one customized metric.
struct MetricWeights {
    upward: Vec<u32>,
    downward: Vec<u32>,
}

/// A hierarchy arc position in [`CustomizationContext::transition_arc`]:
/// an upward arc position, or a downward one with [`DOWNWARD_ARC`] set.
/// Positions stay far below the flag bit.
type ArcRef = u64;
/// Sentinel for a transition without a hierarchy arc of its own.
const NO_ARC: ArcRef = u64::MAX;
/// Marks a downward arc position in an [`ArcRef`].
const DOWNWARD_ARC: ArcRef = 1 << 63;

/// Metric-independent lookup tables shared by every customization run.
struct CustomizationTables {
    /// Hierarchy arc of every static, non-forbidden edge transition,
    /// aligned with `edge_transition_edges`.
    transition_arc: Vec<ArcRef>,
    /// Independent elimination subtrees (CSR over `task_middles`), each
    /// listed in rank order. Every lower neighbour of a middle lies in its
    /// subtree, so subtrees relax concurrently, each one sequentially.
    task_first: Vec<u32>,
    /// Middle ranks of the tasks.
    task_middles: Vec<u32>,
    /// Middle ranks above every task subtree, ascending, relaxed after all
    /// tasks.
    top_middles: Vec<u32>,
}

/// The tables of one hierarchy with the hierarchy itself.
struct CustomizationContext<'a> {
    bundle: &'a DatasetAccelerationBundle,
    tables: std::borrow::Cow<'a, CustomizationTables>,
}

impl Clone for CustomizationTables {
    fn clone(&self) -> Self {
        Self {
            transition_arc: self.transition_arc.clone(),
            task_first: self.task_first.clone(),
            task_middles: self.task_middles.clone(),
            top_middles: self.top_middles.clone(),
        }
    }
}

/// Customizes one hierarchy for many metrics over the same traversable
/// edges (traffic buckets, cost models): the metric-independent tables,
/// about two thirds of a one-off customization, are built once.
pub struct CostCustomizer {
    tables: CustomizationTables,
    hierarchy_key: u64,
    mode_bit: u16,
    /// Bit set of the edges with a generalized cost.
    usable: Vec<u64>,
}

fn usable_edge_set(edge_metrics: &[CompiledEdgeMetric]) -> Vec<u64> {
    let mut usable = vec![0_u64; edge_metrics.len().div_ceil(64)];
    for (edge_index, metric) in edge_metrics.iter().enumerate() {
        if metric.generalized_cost().is_some() {
            usable[edge_index / 64] |= 1 << (edge_index % 64);
        }
    }
    usable
}

impl CostCustomizer {
    /// Tables for the hierarchy `acceleration` and the traversable edges of
    /// `metrics`; `None` when the bundles do not belong together.
    pub fn new(
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        acceleration: &DatasetAccelerationBundle,
    ) -> Option<Self> {
        let edge_metrics = &metrics.edge_metrics;
        if !customization_shapes_match(acceleration, topology, edge_metrics) {
            return None;
        }
        let mode_bit = metrics.mode.access_bit();
        Some(Self {
            tables: CustomizationTables::new(acceleration, topology, edge_metrics, mode_bit),
            hierarchy_key: acceleration.hierarchy_key,
            mode_bit,
            usable: usable_edge_set(edge_metrics),
        })
    }

    /// The `(upward, downward)` generalized-cost weights
    /// [`customize_acceleration`] computes for `metrics`, bit for bit.
    /// `None` when `metrics` has another mode, hierarchy or set of
    /// traversable edges than the tables were built for.
    pub fn customize(
        &self,
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        acceleration: &DatasetAccelerationBundle,
    ) -> Option<(Vec<u32>, Vec<u32>)> {
        let edge_metrics = &metrics.edge_metrics;
        if acceleration.hierarchy_key != self.hierarchy_key
            || metrics.mode.access_bit() != self.mode_bit
            || edge_metrics.len().div_ceil(64) != self.usable.len()
            || acceleration.state_count() != edge_metrics.len()
            || usable_edge_set(edge_metrics) != self.usable
        {
            return None;
        }
        let context = CustomizationContext {
            bundle: acceleration,
            tables: std::borrow::Cow::Borrowed(&self.tables),
        };
        let weights = context.customize(
            topology,
            cost_base_weight(topology, edge_metrics, &metrics.turn_costs, self.mode_bit),
            |_| {},
        );
        Some((weights.upward, weights.downward))
    }
}

/// Sentinel for "no vertex" in elimination-tree arrays.
const NO_VERTEX: u32 = u32::MAX;

/// Middles with at least this many triangles relax their incoming arcs in
/// parallel; smaller ones run on one thread.
const PARALLEL_MIDDLE_TRIANGLES: usize = 4096;

/// The hierarchy arc `tail -> head` (ranks) as an [`ArcRef`], if the
/// hierarchy has it.
fn find_arc(bundle: &DatasetAccelerationBundle, tail: u32, head: u32) -> Option<ArcRef> {
    if tail < head {
        bundle
            .upward_position(tail, head)
            .map(|position| position as ArcRef)
    } else {
        bundle
            .downward_position(tail, head)
            .map(|position| position as ArcRef | DOWNWARD_ARC)
    }
}

/// Hierarchy arc of every static, non-forbidden edge transition, aligned
/// with `edge_transition_edges`.
fn transition_arcs(
    bundle: &DatasetAccelerationBundle,
    topology: &TopologyBundle,
    edge_metrics: &[CompiledEdgeMetric],
    mode_bit: u16,
) -> Vec<ArcRef> {
    let edge_count = topology.edge_count();
    let transitions = &topology.edge_based_topology;
    let pairwise_forbidden_turns = build_pairwise_forbidden_turn_table(topology, mode_bit);
    let usable = |edge_index: usize| {
        edge_metrics[edge_index].generalized_cost().is_some()
            && is_statically_usable(topology, edge_index, mode_bit)
    };
    // Base arcs mirror the exact engine's transition construction: both
    // endpoint edges traversable and static, the pairwise turn allowed.
    (0..edge_count)
        .into_par_iter()
        .flat_map_iter(|edge_index| {
            let range = transitions.edge_transition_first_out[edge_index] as usize
                ..transitions.edge_transition_first_out[edge_index + 1] as usize;
            let pairwise_forbidden_turns = &pairwise_forbidden_turns;
            transitions.edge_transition_edges[range]
                .iter()
                .map(move |&next_edge| {
                    let next_index = next_edge as usize;
                    if next_index == edge_index
                        || next_index >= edge_count
                        || !usable(edge_index)
                        || !usable(next_index)
                        || pairwise_forbidden_turns[edge_index]
                            .binary_search(&next_edge)
                            .is_ok()
                    {
                        return NO_ARC;
                    }
                    find_arc(
                        bundle,
                        bundle.edge_rank[edge_index],
                        bundle.edge_rank[next_index],
                    )
                    .unwrap_or(NO_ARC)
                })
        })
        .collect()
}

/// Splits the elimination order into independent subtrees (CSR of middle
/// ranks in rank order) plus the remaining top middles in rank order.
fn elimination_tasks(bundle: &DatasetAccelerationBundle) -> (Vec<u32>, Vec<u32>, Vec<u32>) {
    let states = bundle.state_count();
    // With one or two workers the tree costs more than it saves: run every
    // middle in rank order instead.
    if rayon::current_num_threads() <= 2 {
        return (vec![0], Vec::new(), (0..states as u32).collect());
    }
    // Elimination tree (Liu's algorithm with path compression). Middle
    // `v` reads `x -> v` and `v -> y`, whose lower triangles have middles
    // `u` with `u -> v` upward or `v -> u` downward: `v`'s lower
    // neighbours. Linking every lower neighbour's current root under `v`
    // makes each of them a descendant of `v`.
    let mut upward_in_first = vec![0_u64; states + 1];
    for &head in bundle.upward_head.iter() {
        upward_in_first[head as usize + 1] += 1;
    }
    for rank in 0..states {
        upward_in_first[rank + 1] += upward_in_first[rank];
    }
    let mut upward_in_tail = vec![0_u32; bundle.upward_head.len()];
    let mut write_positions = upward_in_first[..states].to_vec();
    for tail in 0..states {
        for &head in &bundle.upward_head[bundle.upward_range(tail)] {
            let write_index = &mut write_positions[head as usize];
            upward_in_tail[*write_index as usize] = tail as u32;
            *write_index += 1;
        }
    }
    drop(write_positions);
    let mut parent = vec![NO_VERTEX; states];
    let mut ancestor = vec![NO_VERTEX; states];
    for middle in 0..states as u32 {
        let lower_neighbours = upward_in_tail[upward_in_first[middle as usize] as usize
            ..upward_in_first[middle as usize + 1] as usize]
            .iter()
            .chain(&bundle.downward_head[bundle.downward_out_range(middle as usize)]);
        for &neighbour in lower_neighbours {
            let mut root = neighbour;
            while ancestor[root as usize] != NO_VERTEX && ancestor[root as usize] != middle {
                let next = ancestor[root as usize];
                ancestor[root as usize] = middle;
                root = next;
            }
            if ancestor[root as usize] == NO_VERTEX && root != middle {
                ancestor[root as usize] = middle;
                parent[root as usize] = middle;
            }
        }
    }
    drop((ancestor, upward_in_first, upward_in_tail));

    // Cut the tree into subtrees of at most `task_limit` middles.
    let mut subtree_size = vec![1_u32; states];
    for middle in 0..states {
        let parent_index = parent[middle];
        if parent_index != NO_VERTEX {
            subtree_size[parent_index as usize] += subtree_size[middle];
        }
    }
    let task_limit = (states / 256).max(1024) as u32;
    let mut task = vec![NO_VERTEX; states];
    let mut task_count = 0_u32;
    for middle in (0..states).rev() {
        let parent_index = parent[middle];
        task[middle] = if subtree_size[middle] > task_limit {
            NO_VERTEX
        } else if parent_index != NO_VERTEX && task[parent_index as usize] != NO_VERTEX {
            task[parent_index as usize]
        } else {
            task_count += 1;
            task_count - 1
        };
    }
    let mut task_first = vec![0_u32; task_count as usize + 1];
    let mut top_middles = Vec::new();
    for (middle, &task_index) in task.iter().enumerate() {
        match task_index {
            NO_VERTEX => top_middles.push(middle as u32),
            task_index => task_first[task_index as usize + 1] += 1,
        }
    }
    for index in 0..task_count as usize {
        task_first[index + 1] += task_first[index];
    }
    let mut task_middles = vec![0_u32; task_first[task_count as usize] as usize];
    let mut write_positions = task_first[..task_count as usize].to_vec();
    for (middle, &task_index) in task.iter().enumerate() {
        if task_index != NO_VERTEX {
            let write_index = &mut write_positions[task_index as usize];
            task_middles[*write_index as usize] = middle as u32;
            *write_index += 1;
        }
    }

    (task_first, task_middles, top_middles)
}

impl CustomizationTables {
    fn new(
        bundle: &DatasetAccelerationBundle,
        topology: &TopologyBundle,
        edge_metrics: &[CompiledEdgeMetric],
        mode_bit: u16,
    ) -> Self {
        let (transition_arc, tasks) = rayon::join(
            || transition_arcs(bundle, topology, edge_metrics, mode_bit),
            || elimination_tasks(bundle),
        );
        let (task_first, task_middles, top_middles) = tasks;
        Self {
            transition_arc,
            task_first,
            task_middles,
            top_middles,
        }
    }
}

impl<'a> CustomizationContext<'a> {
    fn new(
        bundle: &'a DatasetAccelerationBundle,
        topology: &TopologyBundle,
        edge_metrics: &[CompiledEdgeMetric],
        mode_bit: u16,
    ) -> Self {
        Self {
            bundle,
            tables: std::borrow::Cow::Owned(CustomizationTables::new(
                bundle,
                topology,
                edge_metrics,
                mode_bit,
            )),
        }
    }

    /// Basic customization of one metric. Phase 1 gives every base arc the
    /// minimum `base_weight(edge, next)` of its transitions; phase 2 relaxes
    /// lower triangles `w(x -> y) = min(w(x -> y), w(x -> v) + w(v -> y))`:
    /// independent elimination subtrees concurrently (each in rank order),
    /// then the remaining top middles in rank order. Both child arcs of a
    /// triangle are final before its middle runs, and `min` is
    /// order-independent, so the result is identical to a sequential pass
    /// in rank order.
    /// `on_progress` receives the number of processed middles.
    fn customize(
        &self,
        topology: &TopologyBundle,
        base_weight: impl Fn(usize, usize) -> f64 + Sync,
        mut on_progress: impl FnMut(usize),
    ) -> MetricWeights {
        let bundle = self.bundle;
        let transitions = &topology.edge_based_topology;
        let infinite = |len: usize| {
            (0..len)
                .map(|_| AtomicU32::new(CCH_WEIGHT_INFINITY))
                .collect::<Vec<_>>()
        };
        let upward = infinite(bundle.upward_head.len());
        let downward = infinite(bundle.downward_tail.len());
        let target = |arc: ArcRef| {
            if arc & DOWNWARD_ARC != 0 {
                &downward[(arc & !DOWNWARD_ARC) as usize]
            } else {
                &upward[arc as usize]
            }
        };

        (0..topology.edge_count())
            .into_par_iter()
            .for_each(|edge_index| {
                let start = transitions.edge_transition_first_out[edge_index] as usize;
                let end = transitions.edge_transition_first_out[edge_index + 1] as usize;
                for transition in start..end {
                    let arc = self.tables.transition_arc[transition];
                    if arc == NO_ARC {
                        continue;
                    }
                    let weight = base_weight(
                        edge_index,
                        transitions.edge_transition_edges[transition] as usize,
                    );
                    if !weight.is_finite() {
                        continue;
                    }
                    target(arc).fetch_min(encode_cch_weight(weight), Ordering::Relaxed);
                }
            });

        // Relaxes every triangle `tail -> middle -> head` of one incoming arc.
        let relax_incoming = |incoming_arc: usize, outgoing: std::ops::Range<usize>| {
            let incoming_weight = downward[incoming_arc].load(Ordering::Relaxed);
            if incoming_weight == CCH_WEIGHT_INFINITY {
                return;
            }
            let tail = bundle.downward_tail[incoming_arc];
            for outgoing_arc in outgoing {
                let head = bundle.upward_head[outgoing_arc];
                if head == tail {
                    continue;
                }
                let outgoing_weight = upward[outgoing_arc].load(Ordering::Relaxed);
                if outgoing_weight == CCH_WEIGHT_INFINITY {
                    continue;
                }
                let candidate = add_cch_weights(incoming_weight, outgoing_weight);
                if let Some(arc) = find_arc(bundle, tail, head) {
                    let target = target(arc);
                    if candidate < target.load(Ordering::Relaxed) {
                        target.fetch_min(candidate, Ordering::Relaxed);
                    }
                }
            }
        };
        let relax_middle = |middle: u32, parallel: bool| {
            let incoming = bundle.downward_range(middle as usize);
            let outgoing = bundle.upward_range(middle as usize);
            if parallel && incoming.len() * outgoing.len() >= PARALLEL_MIDDLE_TRIANGLES {
                // Distinct incoming arcs write distinct tail rows.
                incoming
                    .into_par_iter()
                    .for_each(|incoming_arc| relax_incoming(incoming_arc, outgoing.clone()));
            } else {
                for incoming_arc in incoming {
                    relax_incoming(incoming_arc, outgoing.clone());
                }
            }
        };
        let done = AtomicUsize::new(0);
        self.tables.task_first.par_windows(2).for_each(|task| {
            let middles = &self.tables.task_middles[task[0] as usize..task[1] as usize];
            for &middle in middles {
                relax_middle(middle, false);
            }
            done.fetch_add(middles.len(), Ordering::Relaxed);
        });
        let mut done = done.into_inner();
        on_progress(done);
        let parallel = rayon::current_num_threads() > 1;
        for (index, &middle) in self.tables.top_middles.iter().enumerate() {
            relax_middle(middle, parallel);
            if index % 1024 == 1023 {
                done += 1024;
                on_progress(done);
            }
        }
        on_progress(self.tables.task_middles.len() + self.tables.top_middles.len());
        let into_weights = |weights: Vec<AtomicU32>| {
            weights
                .into_iter()
                .map(AtomicU32::into_inner)
                .collect::<Vec<_>>()
        };
        MetricWeights {
            upward: into_weights(upward),
            downward: into_weights(downward),
        }
    }
}

/// CCH basic customization for generalized cost and, when
/// `service_area_metrics` is set, the travel-time and distance weight sets
/// used by fixed-point one-to-all sweeps on time- and distance-limited
/// isochrones. The runs are independent and execute concurrently; only the
/// generalized-cost run reports progress.
#[allow(clippy::too_many_arguments)]
fn compile_acceleration_with_progress(
    bundle: &DatasetAccelerationBundle,
    source_acceleration_bundle_id: CacheBundleId,
    topology: &TopologyBundle,
    edge_metrics: &[CompiledEdgeMetric],
    turns: &CompiledTurnCostConfig,
    mode_bit: u16,
    service_area_metrics: bool,
    progress: &mut impl FnMut(ProfileCompileProgress),
) -> CompiledAcceleration {
    let edge_count = topology.edge_count();
    let upward_len = bundle.upward_head.len();
    let downward_len = bundle.downward_tail.len();
    let result = |upward_weight: Vec<u32>, downward_weight: Vec<u32>| CompiledAcceleration {
        schema_version: COMPILED_ACCELERATION_SCHEMA_VERSION,
        source_acceleration_bundle_id: source_acceleration_bundle_id.clone(),
        source_hierarchy_key: bundle.hierarchy_key,
        algorithm: bundle.algorithm.clone(),
        upward_weight: upward_weight.into(),
        downward_weight: downward_weight.into(),
        time_upward_weight: Column::new(),
        time_downward_weight: Column::new(),
        distance_upward_weight: Column::new(),
        distance_downward_weight: Column::new(),
        cost_weights_overflow: None,
    };
    if !customization_shapes_match(bundle, topology, edge_metrics) {
        // Shape mismatch: emit empty weights; engine preparation rejects the
        // bundle with a re-import error instead of silently degrading.
        return result(Vec::new(), Vec::new());
    }

    emit_compile_progress(
        progress,
        ProfileCompileStage::CompileAcceleration,
        Some(0.0),
        format!("Customizing CCH 0% (upward {upward_len} arcs, downward {downward_len} arcs)"),
    );

    let context = CustomizationContext::new(bundle, topology, edge_metrics, mode_bit);
    let mut reporter = PercentReporter::starting_at_zero();
    #[cfg(not(all(target_family = "wasm", not(target_feature = "atomics"))))]
    let (cost, time, distance) = std::thread::scope(|scope| {
        let time = service_area_metrics.then(|| {
            scope.spawn(|| {
                representable(context.customize(
                    topology,
                    time_base_weight(topology, edge_metrics, turns),
                    |_| {},
                ))
            })
        });
        let distance = service_area_metrics.then(|| {
            scope.spawn(|| {
                representable(context.customize(topology, distance_base_weight(topology), |_| {}))
            })
        });
        let cost = context.customize(
            topology,
            cost_base_weight(topology, edge_metrics, turns, mode_bit),
            |done| {
                reporter.emit_if_needed(
                    done as u64,
                    edge_count as u64,
                    ProfileCompileStage::CompileAcceleration,
                    progress,
                    |percent| format!("Customizing CCH {percent:.0}% ({done}/{edge_count})"),
                );
            },
        );
        let join = |handle: Option<std::thread::ScopedJoinHandle<'_, _>>| {
            handle
                .and_then(|handle| handle.join().expect("metric customization panicked"))
                .unwrap_or_default()
        };
        (cost, join(time), join(distance))
    });
    // Wasm without threads: the same three customizations, one after another.
    #[cfg(all(target_family = "wasm", not(target_feature = "atomics")))]
    let (cost, time, distance) = {
        let time = service_area_metrics
            .then(|| {
                representable(context.customize(
                    topology,
                    time_base_weight(topology, edge_metrics, turns),
                    |_| {},
                ))
            })
            .flatten()
            .unwrap_or_default();
        let distance = service_area_metrics
            .then(|| {
                representable(context.customize(topology, distance_base_weight(topology), |_| {}))
            })
            .flatten()
            .unwrap_or_default();
        let cost = context.customize(
            topology,
            cost_base_weight(topology, edge_metrics, turns, mode_bit),
            |done| {
                reporter.emit_if_needed(
                    done as u64,
                    edge_count as u64,
                    ProfileCompileStage::CompileAcceleration,
                    progress,
                    |percent| format!("Customizing CCH {percent:.0}% ({done}/{edge_count})"),
                );
            },
        );
        (cost, time, distance)
    };

    emit_compile_progress(
        progress,
        ProfileCompileStage::CompileAcceleration,
        Some(100.0),
        format!("Customizing CCH 100% (upward {upward_len} arcs, downward {downward_len} arcs)"),
    );

    CompiledAcceleration {
        time_upward_weight: time.0.into(),
        time_downward_weight: time.1.into(),
        distance_upward_weight: distance.0.into(),
        distance_downward_weight: distance.1.into(),
        ..result(cost.upward, cost.downward)
    }
}

/// Persisted edge lengths are whole metres. Recover physical length only when
/// rounding erased a real segment, otherwise retain the existing distance
/// contract. Truly coincident graph connectors still have zero length.
fn traversal_length_m(topology: &TopologyBundle, edge: &netweevil_core::DirectedEdge) -> f64 {
    if edge.length_m != 0 {
        return f64::from(edge.length_m);
    }
    let Some((from, to)) = topology
        .nodes
        .get(edge.from.0 as usize)
        .zip(topology.nodes.get(edge.to.0 as usize))
    else {
        return 0.0;
    };
    netweevil_core::geo::distance_3d_meters(
        from.lon(),
        from.lat(),
        from.z(),
        to.lon(),
        to.lat(),
        to.z(),
    )
}

fn build_pairwise_forbidden_turn_table(topology: &TopologyBundle, mode_bit: u16) -> Vec<Vec<u32>> {
    let mut forbidden = vec![Vec::new(); topology.edge_count()];
    for restriction in topology.turn_restrictions.iter().filter(|restriction| {
        restriction.mode_mask.contains(mode_bit) && restriction.applies_statically()
    }) {
        if restriction.edge_path.len() != 2 {
            continue;
        }
        let from_edge = restriction.edge_path[0].0 as usize;
        let to_edge = restriction.edge_path[1].0;
        forbidden[from_edge].push(to_edge);
    }
    for blocked in &mut forbidden {
        blocked.sort_unstable();
        blocked.dedup();
    }
    forbidden
}

/// Static routing and the hierarchy skip edges that exist only for
/// time-dependent searches: scenario-materialized directions and edges whose
/// access for the mode comes from a time condition alone.
pub fn is_statically_usable(topology: &TopologyBundle, edge_index: usize, mode_bit: u16) -> bool {
    topology.routing_edge(edge_index).flags & EDGE_FLAG_TEMPORAL_MATERIALIZED_DIRECTION == 0
        && topology
            .edge_profile(edge_index)
            .access_mask
            .contains(mode_bit)
}

#[cfg(test)]
mod tests;
