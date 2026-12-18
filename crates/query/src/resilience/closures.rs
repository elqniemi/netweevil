//! Closures named in a request, and the selector that picks structures by
//! their properties.

use anyhow::{Result, bail};
use netweevil_core::{RoadClass, TopologyBundle};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use super::structures::{Structure, StructureKind, StructureLimits, structure_name_and_ref};
use super::{ResilienceContext, StructureStatus};
use crate::avoid::{AvoidOptions, AvoidPoint, AvoidPolygon, resolve_avoid};

/// Every edge within `radius_m` of a point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClosurePoint {
    pub lon: f64,
    pub lat: f64,
    #[serde(default = "default_reach_m")]
    pub radius_m: f64,
}

/// Every edge within `buffer_m` of a line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClosureLine {
    /// `[lon, lat]` points.
    pub points: Vec<[f64; 2]>,
    #[serde(default = "default_reach_m")]
    pub buffer_m: f64,
}

fn default_reach_m() -> f64 {
    25.0
}

/// Which structures a request means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StructureScope {
    /// Every structure of the network.
    #[default]
    All,
    /// Structures on the best route.
    BestRoute,
    /// Structures on the best route or on an alternative.
    Routes,
}

/// Picks structures by their properties. Every field that is set must
/// match. An empty selector matches every structure.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StructureSelector {
    #[serde(default)]
    pub scope: StructureScope,
    /// Structures within this distance of a route, in metres. Structures on
    /// a route match too. The routes are those of `scope`: the best route
    /// for `best_route`, every route of the request otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    /// Structures with one of these OSM ways.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub way_ids: Vec<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<StructureKind>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub road_classes: Vec<RoadClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_length_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_length_m: Option<f64>,
    /// `[west, south, east, north]`: the middle of the structure is inside.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[f64; 4]>,
    /// GeoJSON polygon coordinates: the middle of the structure is inside.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polygon: Option<Vec<Vec<[f64; 2]>>>,
    /// Structures with a weight limit in OSM below this value, in tonnes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight_limit_below_t: Option<f64>,
    /// Structures with a height limit in OSM below this value, in metres.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height_limit_below_m: Option<f64>,
    /// Structures whose name or route number contains this text; case is
    /// ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Structures with one of these statuses. Not for closure rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statuses: Vec<StructureStatus>,
}

impl StructureSelector {
    pub(crate) fn needs_routes(&self) -> bool {
        self.scope != StructureScope::All || self.within_m.is_some()
    }

    /// The route part of the selector. `routes` are the ranks of the routes
    /// that use the structure.
    pub(crate) fn matches_scope(
        &self,
        routes: Option<&[u32]>,
        near: Option<&NearRoutes>,
        structure: &Structure,
    ) -> bool {
        let on_best = routes.is_some_and(|routes| routes.contains(&0));
        match near {
            // With a distance, the scope says which routes the distance is
            // measured from: `near` holds those routes.
            Some(near) => {
                let on_measured = match self.scope {
                    StructureScope::BestRoute => on_best,
                    StructureScope::All | StructureScope::Routes => routes.is_some(),
                };
                on_measured || near.contains(structure)
            }
            None => match self.scope {
                StructureScope::All => true,
                StructureScope::BestRoute => on_best,
                StructureScope::Routes => routes.is_some(),
            },
        }
    }

    /// Whether `within_m` is measured from the route of rank `rank`.
    pub(crate) fn measures_from(&self, rank: usize) -> bool {
        self.scope != StructureScope::BestRoute || rank == 0
    }

    /// The part of the selector that does not depend on routes.
    pub(crate) fn matches(
        &self,
        context: &ResilienceContext<'_>,
        structure: &Structure,
        status: Option<StructureStatus>,
    ) -> bool {
        if !self.ids.is_empty() && !self.ids.contains(&structure.id) {
            return false;
        }
        if !self.way_ids.is_empty()
            && !self
                .way_ids
                .iter()
                .any(|way| structure.way_ids.binary_search(way).is_ok())
        {
            return false;
        }
        if !self.kinds.is_empty() && !self.kinds.contains(&structure.kind) {
            return false;
        }
        if !self.road_classes.is_empty() && !self.road_classes.contains(&structure.road_class) {
            return false;
        }
        if self
            .min_length_m
            .is_some_and(|min| structure.length_m < min)
            || self
                .max_length_m
                .is_some_and(|max| structure.length_m > max)
        {
            return false;
        }
        let [lon, lat] = structure.center();
        if let Some([west, south, east, north]) = self.bbox
            && !(lon >= west && lon <= east && lat >= south && lat <= north)
        {
            return false;
        }
        if let Some(rings) = &self.polygon
            && !point_in_polygon([lon, lat], rings)
        {
            return false;
        }
        if self.weight_limit_below_t.is_some() || self.height_limit_below_m.is_some() {
            let limits =
                StructureLimits::of(context.topology(), context.engine.metrics(), structure);
            if let Some(below) = self.weight_limit_below_t
                && limits.max_weight_t.is_none_or(|limit| limit >= below)
            {
                return false;
            }
            if let Some(below) = self.height_limit_below_m
                && limits.max_height_m.is_none_or(|limit| limit >= below)
            {
                return false;
            }
        }
        if let Some(text) = &self.name {
            let text = text.to_lowercase();
            let (name, reference) =
                structure_name_and_ref(context.topology(), context.names, structure);
            if ![name, reference]
                .into_iter()
                .flatten()
                .any(|value| value.to_lowercase().contains(&text))
            {
                return false;
            }
        }
        if !self.statuses.is_empty()
            && let Some(status) = status
            && !self.statuses.contains(&status)
        {
            return false;
        }
        true
    }
}

fn point_in_polygon(point: [f64; 2], rings: &[Vec<[f64; 2]>]) -> bool {
    let Some((outer, holes)) = rings.split_first() else {
        return false;
    };
    crate::avoid::point_in_ring(point, outer)
        && !holes
            .iter()
            .any(|hole| crate::avoid::point_in_ring(point, hole))
}

const METERS_PER_DEGREE: f64 = 111_320.0;

/// The points of a set of routes in a grid, to test whether a structure is
/// within a distance of a route.
pub(crate) struct NearRoutes {
    within_m: f64,
    cell_lat: f64,
    cell_lon: f64,
    lon_scale: f64,
    cells: FxHashMap<(i64, i64), Vec<[f64; 2]>>,
}

impl NearRoutes {
    pub(crate) fn new(topology: &TopologyBundle, edges: &[usize], within_m: f64) -> Self {
        let within_m = within_m.max(1.0);
        let mut points = Vec::new();
        let step_m = (within_m / 2.0).max(25.0);
        let mut seen = FxHashSet::default();
        for &edge in edges {
            if !seen.insert(edge) {
                continue;
            }
            let line = topology.edge_geometry(edge);
            for pair in line.windows(2) {
                let (from, to) = (pair[0], pair[1]);
                let length_m = ((to[0] - from[0]) * METERS_PER_DEGREE * from[1].to_radians().cos())
                    .hypot((to[1] - from[1]) * METERS_PER_DEGREE);
                let steps = (length_m / step_m).ceil().max(1.0) as usize;
                for step in 0..=steps {
                    let share = step as f64 / steps as f64;
                    points.push([
                        from[0] + (to[0] - from[0]) * share,
                        from[1] + (to[1] - from[1]) * share,
                    ]);
                }
            }
        }
        let mean_lat = if points.is_empty() {
            0.0
        } else {
            points.iter().map(|point| point[1]).sum::<f64>() / points.len() as f64
        };
        let lon_scale = mean_lat.to_radians().cos().max(0.05);
        // Cells a fifth wider than the distance, so that the nine cells
        // around a point hold every route point within the distance at any
        // latitude of the routes.
        let cell_lat = within_m * 1.2 / METERS_PER_DEGREE;
        let cell_lon = cell_lat / lon_scale;
        let mut near = Self {
            within_m,
            cell_lat,
            cell_lon,
            lon_scale,
            cells: FxHashMap::default(),
        };
        for point in points {
            near.cells.entry(near.cell(point)).or_default().push(point);
        }
        near
    }

    fn cell(&self, point: [f64; 2]) -> (i64, i64) {
        (
            (point[0] / self.cell_lon).floor() as i64,
            (point[1] / self.cell_lat).floor() as i64,
        )
    }

    fn near_point(&self, point: [f64; 2]) -> bool {
        let (column, row) = self.cell(point);
        for d_column in -1..=1 {
            for d_row in -1..=1 {
                let Some(points) = self.cells.get(&(column + d_column, row + d_row)) else {
                    continue;
                };
                if points.iter().any(|other| {
                    let d_lon = (other[0] - point[0])
                        * METERS_PER_DEGREE
                        * point[1].to_radians().cos().max(self.lon_scale * 0.5);
                    let d_lat = (other[1] - point[1]) * METERS_PER_DEGREE;
                    d_lon.hypot(d_lat) <= self.within_m
                }) {
                    return true;
                }
            }
        }
        false
    }

    /// Whether the middle or a corner of the bounds of `structure` is within
    /// the distance of a route.
    pub(crate) fn contains(&self, structure: &Structure) -> bool {
        let [west, south, east, north] = structure.bounds;
        [
            structure.center(),
            [west, south],
            [east, north],
            [west, north],
            [east, south],
        ]
        .into_iter()
        .any(|point| self.near_point(point))
    }
}

/// Roads that a request closes. Each entry closes every directed edge that
/// it matches, in both travel directions.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClosureSet {
    /// Ids of bridges and tunnels, as the structure inventory gives them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub structure_ids: Vec<String>,
    /// OSM way ids.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub way_ids: Vec<i64>,
    /// Road names or route numbers (`A2`); case is ignored.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<ClosurePoint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<ClosureLine>,
    /// GeoJSON polygon coordinates: every edge that touches the polygon.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub polygons: Vec<Vec<Vec<[f64; 2]>>>,
    /// Every structure that a selector matches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<StructureSelector>,
}

/// The edges that a closure set closes.
#[derive(Debug, Default)]
pub(crate) struct ResolvedClosures {
    pub(crate) edges: FxHashSet<u32>,
    pub(crate) unmatched: Vec<String>,
}

impl ClosureSet {
    pub fn is_empty(&self) -> bool {
        self.structure_ids.is_empty()
            && self.way_ids.is_empty()
            && self.names.is_empty()
            && self.points.is_empty()
            && self.lines.is_empty()
            && self.polygons.is_empty()
            && self.rules.is_empty()
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.structure_ids.len()
            + self.way_ids.len()
            + self.names.len()
            + self.points.len()
            + self.lines.len()
            + self.polygons.len()
            + self.rules.len()
    }

    /// Adds the entries of `other` that this set does not have.
    pub fn merge(&mut self, other: &Self) {
        fn add<T: PartialEq + Clone>(into: &mut Vec<T>, from: &[T]) {
            for entry in from {
                if !into.contains(entry) {
                    into.push(entry.clone());
                }
            }
        }
        add(&mut self.structure_ids, &other.structure_ids);
        add(&mut self.way_ids, &other.way_ids);
        add(&mut self.names, &other.names);
        add(&mut self.points, &other.points);
        add(&mut self.lines, &other.lines);
        add(&mut self.polygons, &other.polygons);
        add(&mut self.rules, &other.rules);
    }

    /// Removes the entries that `other` has too. Returns how many.
    pub fn remove(&mut self, other: &Self) -> usize {
        fn drop_entries<T: PartialEq>(from: &mut Vec<T>, entries: &[T]) -> usize {
            let before = from.len();
            from.retain(|entry| !entries.contains(entry));
            before - from.len()
        }
        drop_entries(&mut self.structure_ids, &other.structure_ids)
            + drop_entries(&mut self.way_ids, &other.way_ids)
            + drop_entries(&mut self.names, &other.names)
            + drop_entries(&mut self.points, &other.points)
            + drop_entries(&mut self.lines, &other.lines)
            + drop_entries(&mut self.polygons, &other.polygons)
            + drop_entries(&mut self.rules, &other.rules)
    }

    /// The directed edges that the set closes on the network of `context`.
    pub(crate) fn resolve(&self, context: &ResilienceContext<'_>) -> Result<ResolvedClosures> {
        let mut resolved = ResolvedClosures::default();
        if self.is_empty() {
            return Ok(resolved);
        }
        let topology = context.topology();
        let structures = &context.structures;
        for id in &self.structure_ids {
            match structures.position(id) {
                Some(position) => resolved
                    .edges
                    .extend(structures.get(position).edges.iter().copied()),
                None => resolved.unmatched.push(format!("structure {id}")),
            }
        }
        for &way in &self.way_ids {
            let before = resolved.edges.len();
            let mut any = false;
            for edge in structures.edges_of_way(way) {
                any = true;
                resolved.edges.insert(edge);
            }
            if !any && resolved.edges.len() == before {
                resolved.unmatched.push(format!("way {way}"));
            }
        }
        if !self.names.is_empty() {
            for (name, edges) in self.names.iter().zip(edges_by_name(context, &self.names)) {
                if edges.is_empty() {
                    resolved.unmatched.push(format!("name {name}"));
                }
                resolved.edges.extend(edges);
            }
        }
        for rule in &self.rules {
            if rule.needs_routes() {
                bail!("a closure rule cannot use `scope` or `within_m`");
            }
            if !rule.statuses.is_empty() {
                bail!("a closure rule cannot use `statuses`");
            }
            let mut any = false;
            for structure in structures.structures() {
                if rule.matches(context, structure, None) {
                    any = true;
                    resolved.edges.extend(structure.edges.iter().copied());
                }
            }
            if !any {
                resolved
                    .unmatched
                    .push("a rule that matches no structure".to_string());
            }
        }
        // Points, lines and polygons go through the avoid code, one entry at
        // a time, so that an entry that matches nothing can be named.
        let mut by_geometry = |avoid: AvoidOptions, label: String| -> Result<()> {
            let edges = resolve_avoid(
                topology,
                context.engine.metrics(),
                context.engine.avoid_spatial_index(),
                &avoid,
            )?;
            if edges.edges.is_empty() {
                resolved.unmatched.push(label);
            }
            resolved
                .edges
                .extend(edges.edges.into_iter().map(|(edge, _)| edge));
            Ok(())
        };
        for point in &self.points {
            by_geometry(
                AvoidOptions {
                    points: vec![AvoidPoint {
                        lon: point.lon,
                        lat: point.lat,
                        radius_m: point.radius_m,
                        penalty_factor: None,
                    }],
                    ..AvoidOptions::default()
                },
                format!("point {},{}", point.lon, point.lat),
            )?;
        }
        for line in &self.lines {
            by_geometry(
                AvoidOptions {
                    points: line_points(line)?,
                    ..AvoidOptions::default()
                },
                "a line".to_string(),
            )?;
        }
        for rings in &self.polygons {
            by_geometry(
                AvoidOptions {
                    polygons: vec![AvoidPolygon {
                        rings: rings.clone(),
                        penalty_factor: None,
                    }],
                    ..AvoidOptions::default()
                },
                "a polygon".to_string(),
            )?;
        }
        // The other travel direction of every closed edge is closed too.
        let twins = resolved
            .edges
            .iter()
            .flat_map(|&edge| {
                let routing = topology.routing_edge(edge as usize);
                let way = topology.edge_source_way_id(edge as usize);
                structures.edges_of_way(way).filter(move |&other| {
                    let twin = topology.routing_edge(other as usize);
                    twin.from == routing.to && twin.to == routing.from
                })
            })
            .collect::<Vec<_>>();
        resolved.edges.extend(twins);
        Ok(resolved)
    }
}

/// Points along a line, a buffer apart, each with the buffer as its radius.
fn line_points(line: &ClosureLine) -> Result<Vec<AvoidPoint>> {
    if line.points.len() < 2 {
        bail!("a closure line needs at least two points");
    }
    if !(line.buffer_m > 0.0 && line.buffer_m <= 10_000.0) {
        bail!("buffer_m of a closure line must be above 0 and at most 10000");
    }
    let mut points = Vec::new();
    for pair in line.points.windows(2) {
        let (from, to) = (pair[0], pair[1]);
        let length_m = ((to[0] - from[0]) * METERS_PER_DEGREE * from[1].to_radians().cos())
            .hypot((to[1] - from[1]) * METERS_PER_DEGREE);
        let steps = (length_m / line.buffer_m).ceil().max(1.0) as usize;
        for step in 0..=steps {
            let share = step as f64 / steps as f64;
            points.push(AvoidPoint {
                lon: from[0] + (to[0] - from[0]) * share,
                lat: from[1] + (to[1] - from[1]) * share,
                radius_m: line.buffer_m,
                penalty_factor: None,
            });
        }
    }
    if points.len() > 10_000 {
        bail!("a closure line is too long for its buffer: use a larger `buffer_m` or a polygon");
    }
    Ok(points)
}

/// For each of `wanted`, the edges whose name or route number is that text.
pub(crate) fn edges_by_name(context: &ResilienceContext<'_>, wanted: &[String]) -> Vec<Vec<u32>> {
    let topology = context.topology();
    let wanted = wanted
        .iter()
        .map(|name| name.trim().to_lowercase())
        .collect::<Vec<_>>();
    let name_list = context
        .names
        .map_or(topology.names.as_slice(), |names| names.names.as_slice());
    let mut by_name_index = FxHashMap::<u32, Vec<usize>>::default();
    for (index, name) in name_list.iter().enumerate() {
        let name = name.to_lowercase();
        for (slot, text) in wanted.iter().enumerate() {
            if &name == text {
                by_name_index.entry(index as u32).or_default().push(slot);
            }
        }
    }
    let mut by_ref_index = FxHashMap::<u32, Vec<usize>>::default();
    if let Some(names) = context.names {
        for (index, value) in names.strings.iter().enumerate() {
            for part in value.split(';') {
                let part = part.trim().to_lowercase();
                for (slot, text) in wanted.iter().enumerate() {
                    if &part == text {
                        by_ref_index.entry(index as u32).or_default().push(slot);
                    }
                }
            }
        }
    }
    let mut edges = vec![Vec::new(); wanted.len()];
    if by_name_index.is_empty() && by_ref_index.is_empty() {
        return edges;
    }
    for edge in 0..topology.edge_count() {
        if let Some(slots) = topology
            .edge_name_index(edge)
            .and_then(|index| by_name_index.get(&index))
        {
            for &slot in slots {
                edges[slot].push(edge as u32);
            }
        }
        if let Some(slots) = context
            .names
            .and_then(|names| names.guidance(edge).reference)
            .and_then(|index| by_ref_index.get(&index))
        {
            for &slot in slots {
                edges[slot].push(edge as u32);
            }
        }
    }
    edges
}
