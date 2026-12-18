//! Certainty scores of road sections, supplied by the user.
//!
//! A score is a number above 0 and at most 1 for a section of road: how
//! certain the user is that the section can be used. The sections are OSM
//! ways. An entry that names a structure, a road name, a point, a line or an
//! area scores every way that it matches; when several entries match a way,
//! the lowest score applies. A way without an entry has the default score.
//!
//! Scores count relative to the best score of the request (the reference).
//! The certainty of a route is the product, over the ways that it uses, of
//! `score / reference`. A way that the route uses in part counts in part:
//! with the share of its length as the exponent. So a route on ways with the
//! best score only has certainty 1, and a request that scores every way the
//! same gives the routes of a request without scores.
//!
//! In a search, each edge has a hazard: `ln(reference / score)` of its way,
//! times the share of the edge in the length of the way in its travel
//! direction. The hazard of a route is the sum over its edges, and its
//! certainty is `exp(-hazard)`. A search minimizes the cost of the profile
//! plus a weight times the hazard.

use std::path::Path;

use anyhow::{Context, Result, bail};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use super::closures::{ClosureLine, ClosurePoint, ClosureSet};
use super::{CertaintySummary, ResilienceContext, WeakestSection};

/// The score of one section. Exactly one of the keys is set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScoreEntry {
    /// Above 0 and at most 1.
    pub score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub way_id: Option<i64>,
    /// Id of a bridge or tunnel from the structure inventory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structure_id: Option<String>,
    /// A road name or a route number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<ClosurePoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<ClosureLine>,
    /// GeoJSON polygon coordinates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polygon: Option<Vec<Vec<[f64; 2]>>>,
}

impl ScoreEntry {
    fn key_count(&self) -> usize {
        usize::from(self.way_id.is_some())
            + usize::from(self.structure_id.is_some())
            + usize::from(self.name.is_some())
            + usize::from(self.point.is_some())
            + usize::from(self.line.is_some())
            + usize::from(self.polygon.is_some())
    }

    fn label(&self) -> String {
        if let Some(way) = self.way_id {
            format!("way {way}")
        } else if let Some(id) = &self.structure_id {
            format!("structure {id}")
        } else if let Some(name) = &self.name {
            format!("name {name}")
        } else if let Some(point) = &self.point {
            format!("point {},{}", point.lon, point.lat)
        } else if self.line.is_some() {
            "a line".to_string()
        } else {
            "a polygon".to_string()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CertaintyOptions {
    #[serde(default)]
    pub scores: Vec<ScoreEntry>,
    /// The score of a way without an entry.
    #[serde(default = "one")]
    pub default_score: f64,
    /// How much cost of the profile (seconds of travel time for a fastest
    /// profile) a route accepts to avoid halving its certainty. With 0 the
    /// scores do not change the routes; the results report them.
    #[serde(default)]
    pub time_per_halving_s: f64,
    /// Ways with a score below this value are not used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_score: Option<f64>,
}

fn one() -> f64 {
    1.0
}

impl Default for CertaintyOptions {
    fn default() -> Self {
        Self {
            scores: Vec::new(),
            default_score: 1.0,
            time_per_halving_s: 0.0,
            min_score: None,
        }
    }
}

fn valid_score(score: f64) -> bool {
    score > 0.0 && score <= 1.0
}

/// The scores of a request on the edges of a network.
pub(crate) struct CertaintyField {
    /// Cost for each unit of hazard.
    pub(crate) weight: f64,
    /// Hazard of each edge. Empty when no way is below the reference.
    hazard: Vec<f32>,
    way_scores: FxHashMap<i64, f64>,
    default_score: f64,
    reference: f64,
    /// Edges of ways below the floor.
    excluded: FxHashSet<u32>,
    excluded_way_count: usize,
    unmatched: Vec<String>,
}

impl CertaintyOptions {
    /// Checks the values that do not depend on a network.
    pub fn validate(&self) -> Result<()> {
        if !valid_score(self.default_score) {
            bail!("certainty.default_score must be above 0 and at most 1");
        }
        if !(self.time_per_halving_s >= 0.0 && self.time_per_halving_s.is_finite()) {
            bail!("certainty.time_per_halving_s must be 0 or more");
        }
        if let Some(floor) = self.min_score
            && !(0.0..=1.0).contains(&floor)
        {
            bail!("certainty.min_score must be from 0 to 1");
        }
        for entry in &self.scores {
            if !valid_score(entry.score) {
                bail!(
                    "the score of {} must be above 0 and at most 1",
                    entry.label()
                );
            }
            if entry.key_count() != 1 {
                bail!(
                    "a score entry needs exactly one of way_id, structure_id, name, point, line \
                     and polygon"
                );
            }
        }
        Ok(())
    }
}

impl CertaintyField {
    pub(crate) fn resolve(
        context: &ResilienceContext<'_>,
        options: &CertaintyOptions,
    ) -> Result<Self> {
        options.validate()?;
        let topology = context.topology();
        let mut way_scores = FxHashMap::<i64, f64>::default();
        let mut unmatched = Vec::new();
        let mut lower = |way: i64, score: f64| {
            let known = way_scores.entry(way).or_insert(score);
            *known = known.min(score);
        };
        for entry in &options.scores {
            if let Some(way) = entry.way_id {
                if context.structures.edges_of_way(way).next().is_some() {
                    lower(way, entry.score);
                } else {
                    unmatched.push(entry.label());
                }
                continue;
            }
            let set = ClosureSet {
                structure_ids: entry.structure_id.iter().cloned().collect(),
                names: entry.name.iter().cloned().collect(),
                points: entry.point.iter().cloned().collect(),
                lines: entry.line.iter().cloned().collect(),
                polygons: entry.polygon.iter().cloned().collect(),
                ..ClosureSet::default()
            };
            let edges = set.resolve(context)?.edges;
            if edges.is_empty() {
                unmatched.push(entry.label());
            }
            let mut ways = edges
                .into_iter()
                .map(|edge| topology.edge_source_way_id(edge as usize))
                .collect::<Vec<_>>();
            ways.sort_unstable();
            ways.dedup();
            for way in ways {
                lower(way, entry.score);
            }
        }
        let reference = way_scores
            .values()
            .copied()
            .fold(options.default_score, f64::max);
        let default_hazard = (reference / options.default_score).ln();
        let floor = options.min_score.unwrap_or(0.0);
        let mut hazard = Vec::new();
        let mut excluded = FxHashSet::default();
        let mut excluded_way_count = 0;
        let dense = default_hazard > 0.0 || options.default_score < floor;
        if dense
            || way_scores
                .values()
                .any(|&score| score < reference || score < floor)
        {
            hazard = vec![0.0_f32; topology.edge_count()];
            let mut mark = |way: i64, score: f64| {
                let way_hazard = (reference / score).ln();
                let below_floor = score < floor;
                if way_hazard <= 0.0 && !below_floor {
                    return;
                }
                excluded_way_count += usize::from(below_floor);
                let (mut forward_m, mut reverse_m) = (0.0, 0.0);
                for edge in context.structures.edges_of_way(way) {
                    let length = f64::from(topology.routing_edge(edge as usize).length_m);
                    if topology.edge_source_direction(edge as usize) < 0 {
                        reverse_m += length;
                    } else {
                        forward_m += length;
                    }
                }
                for edge in context.structures.edges_of_way(way) {
                    if below_floor {
                        excluded.insert(edge);
                    }
                    let length = f64::from(topology.routing_edge(edge as usize).length_m);
                    let total = if topology.edge_source_direction(edge as usize) < 0 {
                        reverse_m
                    } else {
                        forward_m
                    };
                    if total > 0.0 {
                        hazard[edge as usize] = (way_hazard * length / total) as f32;
                    }
                }
            };
            if dense {
                for way in context.structures.way_ids() {
                    let score = way_scores
                        .get(&way)
                        .copied()
                        .unwrap_or(options.default_score);
                    mark(way, score);
                }
            } else {
                for (&way, &score) in &way_scores {
                    mark(way, score);
                }
            }
        }
        Ok(Self {
            weight: options.time_per_halving_s / std::f64::consts::LN_2,
            hazard,
            way_scores,
            default_score: options.default_score,
            reference,
            excluded,
            excluded_way_count,
            unmatched,
        })
    }

    pub(crate) fn hazard(&self, edge: usize) -> f64 {
        self.hazard.get(edge).copied().map_or(0.0, f64::from)
    }

    /// Whether an edge has a hazard: a way is below the reference.
    pub(crate) fn has_hazard(&self) -> bool {
        !self.hazard.is_empty()
    }

    /// The edges of the ways below the floor.
    pub(crate) fn excluded_edges(&self) -> impl Iterator<Item = &u32> {
        self.excluded.iter()
    }

    fn score_of_way(&self, way: i64) -> f64 {
        self.way_scores
            .get(&way)
            .copied()
            .unwrap_or(self.default_score)
    }

    /// The lowest score of a way of `edges`.
    pub(crate) fn lowest_score_of(
        &self,
        topology: &netweevil_core::TopologyBundle,
        edges: &[u32],
    ) -> f64 {
        edges
            .iter()
            .map(|&edge| self.score_of_way(topology.edge_source_way_id(edge as usize)))
            .fold(f64::INFINITY, f64::min)
    }

    /// The certainty of a path, the lowest score on it, and the section
    /// with that score when it is below the reference.
    pub(crate) fn of_path(
        &self,
        context: &ResilienceContext<'_>,
        edges: &[usize],
    ) -> (f64, f64, Option<WeakestSection>) {
        let topology = context.topology();
        let mut hazard = 0.0;
        let mut lowest = f64::INFINITY;
        let mut weakest = None;
        let mut position_m = 0.0;
        for &edge in edges {
            hazard += self.hazard(edge);
            let way = topology.edge_source_way_id(edge);
            let score = self.score_of_way(way);
            if score < lowest {
                lowest = score;
                weakest = Some((edge, way, position_m));
            }
            position_m += f64::from(topology.routing_edge(edge).length_m);
        }
        if edges.is_empty() {
            lowest = self.default_score;
        }
        let weakest = weakest
            .filter(|_| lowest < self.reference)
            .map(|(edge, way, position_m)| {
                let node = &topology.nodes[topology.routing_edge(edge).from.0 as usize];
                let names = context
                    .names
                    .map_or(topology.names.as_slice(), |names| names.names.as_slice());
                WeakestSection {
                    way_id: way,
                    score: lowest,
                    name: topology
                        .edge_name_index(edge)
                        .and_then(|index| names.get(index as usize).cloned()),
                    structure_id: context
                        .structures
                        .of_edge(edge)
                        .map(|position| context.structures.get(position).id.clone()),
                    lon: node.lon(),
                    lat: node.lat(),
                    position_m,
                }
            });
        ((-hazard).exp(), lowest, weakest)
    }

    pub(crate) fn summary(&self) -> CertaintySummary {
        CertaintySummary {
            scored_way_count: self.way_scores.len(),
            reference_score: self.reference,
            default_score: self.default_score,
            excluded_way_count: self.excluded_way_count,
            unmatched: self.unmatched.clone(),
        }
    }
}

/// Reads score entries from a file: JSON (a list of entries, or an object
/// with a `scores` list) or CSV with a header. The CSV columns are `score`
/// and one key for each row: `way_id`, `structure_id`, `name`, or `lon` and
/// `lat` with an optional `radius_m`.
pub fn read_score_entries(path: &Path) -> Result<Vec<ScoreEntry>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading the score file {}", path.display()))?;
    let is_csv = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("csv"));
    if !is_csv {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Document {
            List(Vec<ScoreEntry>),
            Object { scores: Vec<ScoreEntry> },
        }
        let document: Document = serde_json::from_str(&text)
            .with_context(|| format!("parsing the score file {}", path.display()))?;
        return Ok(match document {
            Document::List(scores) | Document::Object { scores } => scores,
        });
    }
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .flexible(true)
        .from_reader(text.as_bytes());
    let header = reader
        .headers()
        .with_context(|| format!("reading the header of the score file {}", path.display()))?
        .iter()
        // A file from a spreadsheet can start with a byte-order mark.
        .map(|column| column.trim_start_matches('\u{feff}').to_lowercase())
        .collect::<Vec<_>>();
    if header.iter().all(String::is_empty) {
        bail!("the score file {} is empty", path.display());
    }
    let column = |name: &str| header.iter().position(|column| column == name);
    let score_column = column("score")
        .with_context(|| format!("the score file {} has no `score` column", path.display()))?;
    let (way, structure, name) = (column("way_id"), column("structure_id"), column("name"));
    let (lon, lat, radius) = (column("lon"), column("lat"), column("radius_m"));
    let mut entries = Vec::new();
    for (number, record) in reader.records().enumerate() {
        let row = || format!("row {} of {}", number + 2, path.display());
        let record = record.with_context(row)?;
        let field = |column: Option<usize>| {
            column
                .and_then(|column| record.get(column))
                .filter(|value| !value.is_empty())
        };
        let number_of = |value: &str| -> Result<f64> {
            value
                .parse::<f64>()
                .with_context(|| format!("{}: `{value}` is not a number", row()))
        };
        let score =
            number_of(field(Some(score_column)).with_context(|| format!("{}: no score", row()))?)?;
        let mut entry = ScoreEntry {
            score,
            way_id: None,
            structure_id: None,
            name: None,
            point: None,
            line: None,
            polygon: None,
        };
        if let Some(value) = field(way) {
            entry.way_id = Some(
                value
                    .parse()
                    .with_context(|| format!("{}: `{value}` is not a way id", row()))?,
            );
        } else if let Some(value) = field(structure) {
            entry.structure_id = Some(value.to_string());
        } else if let Some(value) = field(name) {
            entry.name = Some(value.to_string());
        } else if let (Some(lon), Some(lat)) = (field(lon), field(lat)) {
            entry.point = Some(ClosurePoint {
                lon: number_of(lon)?,
                lat: number_of(lat)?,
                radius_m: field(radius).map(number_of).transpose()?.unwrap_or(25.0),
            });
        } else {
            bail!("{}: no way_id, structure_id, name or lon and lat", row());
        }
        entries.push(entry);
    }
    Ok(entries)
}
