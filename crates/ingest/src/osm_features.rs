//! Tagged OSM features with their geometry: points from nodes, lines and
//! areas from ways, and areas from multipolygon relations. Used to extract
//! demand, candidate sites and environment layers from an extract.
//!
//! The file is read in three passes over disjoint parts of it: relations,
//! then ways, then nodes. Each pass decodes only the blobs of its kind, in
//! parallel, so the whole extract is decoded once.

use std::path::Path;

use anyhow::{Context, Result};
use osmpbfreader::{OsmId, OsmObj, Tags};
use rustc_hash::FxHashMap;

use crate::admin::close_rings;
use crate::pbf::{IdIndex, ObjectKind, OsmSource, PbfFile};

/// Matches objects that carry `key`, with one of `values` when given.
/// Without values, any value except `no` matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsmTagFilter {
    pub key: String,
    pub values: Vec<String>,
}

impl OsmTagFilter {
    /// Parses `key` or `key=value1,value2`.
    pub fn parse(text: &str) -> Result<Self> {
        let (key, values) = match text.split_once('=') {
            Some((key, values)) => (
                key.trim(),
                values
                    .split(',')
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
                    .collect(),
            ),
            None => (text.trim(), Vec::new()),
        };
        if key.is_empty() {
            anyhow::bail!("tag filter '{text}' needs a key");
        }
        Ok(Self {
            key: key.to_string(),
            values,
        })
    }

    pub fn matches(&self, value: Option<&str>) -> bool {
        value.is_some_and(|value| {
            if self.values.is_empty() {
                value != "no"
            } else {
                self.values.iter().any(|wanted| wanted == value)
            }
        })
    }
}

/// What to read: objects matching any filter, with the listed tags kept.
#[derive(Debug, Clone, Default)]
pub struct OsmFeatureQuery {
    pub filters: Vec<OsmTagFilter>,
    /// Tags copied to each feature besides the filter keys.
    pub keep_tags: Vec<String>,
}

impl OsmFeatureQuery {
    fn matches(&self, tags: &Tags) -> bool {
        self.filters
            .iter()
            .any(|filter| filter.matches(tags.get(filter.key.as_str()).map(|v| v.as_str())))
    }

    fn kept_tags(&self, tags: &Tags) -> Vec<(String, String)> {
        let mut kept = tags
            .iter()
            .filter(|(key, _)| {
                self.filters.iter().any(|filter| filter.key == key.as_str())
                    || self.keep_tags.iter().any(|kept| kept == key.as_str())
            })
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect::<Vec<_>>();
        kept.sort();
        kept
    }
}

/// Geometry of a feature, in `(lon, lat)` degrees.
#[derive(Debug, Clone, PartialEq)]
pub enum OsmFeatureGeometry {
    Point(f64, f64),
    /// An open way, or a closed `highway` way without `area=yes`.
    Line(Vec<(f64, f64)>),
    /// Closed rings; the first point is repeated last.
    Area {
        outer: Vec<Vec<(f64, f64)>>,
        inner: Vec<Vec<(f64, f64)>>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct OsmFeature {
    /// `node/<id>`, `way/<id>` or `relation/<id>`.
    pub id: String,
    /// The filter keys and kept tags, sorted by key.
    pub tags: Vec<(String, String)>,
    pub geometry: OsmFeatureGeometry,
}

impl OsmFeature {
    pub fn tag(&self, key: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Debug, Clone, Default)]
pub struct OsmFeatureScan {
    /// Nodes, then ways, then relations, each by id.
    pub features: Vec<OsmFeature>,
    /// Relations dropped because a member is missing or a ring is open.
    pub incomplete_relations: Vec<i64>,
}

/// A matching multipolygon relation before its geometry is known.
struct RelationCandidate {
    id: i64,
    tags: Vec<(String, String)>,
    outer: Vec<i64>,
    inner: Vec<i64>,
}

struct WayCandidate {
    id: i64,
    tags: Vec<(String, String)>,
    nodes: Vec<i64>,
    area: bool,
}

/// Reads the features of an OSM PBF that match `query`.
pub fn scan_osm_features(path: &Path, query: &OsmFeatureQuery) -> Result<OsmFeatureScan> {
    let mut pbf = PbfFile::open(path).with_context(|| format!("opening {}", path.display()))?;
    scan_features(&mut pbf, query)
}

pub(crate) fn scan_features(
    source: &mut impl OsmSource,
    query: &OsmFeatureQuery,
) -> Result<OsmFeatureScan> {
    let mut relations = Vec::<RelationCandidate>::new();
    source.read_pass(
        ObjectKind::Relation,
        |objects| {
            objects
                .filter_map(|object| {
                    let OsmObj::Relation(relation) = object else {
                        return None;
                    };
                    let kind = relation.tags.get("type").map(|value| value.as_str());
                    if !matches!(kind, Some("multipolygon" | "boundary")) {
                        return None;
                    }
                    if !query.matches(&relation.tags) {
                        return None;
                    }
                    let (mut outer, mut inner) = (Vec::new(), Vec::new());
                    for member in &relation.refs {
                        let OsmId::Way(way) = member.member else {
                            continue;
                        };
                        match member.role.as_str() {
                            "inner" => inner.push(way.0),
                            "outer" | "" => outer.push(way.0),
                            _ => {}
                        }
                    }
                    (!outer.is_empty()).then(|| RelationCandidate {
                        id: relation.id.0,
                        tags: query.kept_tags(&relation.tags),
                        outer,
                        inner,
                    })
                })
                .collect::<Vec<_>>()
        },
        |block| relations.extend(block),
        &mut |_| {},
    )?;

    let members = IdIndex::new(
        relations
            .iter()
            .flat_map(|relation| relation.outer.iter().chain(&relation.inner).copied())
            .collect(),
    );
    let mut ways = Vec::<WayCandidate>::new();
    let mut member_nodes = FxHashMap::<i64, Vec<i64>>::default();
    source.read_pass(
        ObjectKind::Way,
        |objects| {
            let mut matched = Vec::new();
            let mut member = Vec::new();
            for object in objects {
                let OsmObj::Way(way) = object else {
                    continue;
                };
                let nodes = || way.nodes.iter().map(|node| node.0).collect::<Vec<_>>();
                if members.contains(way.id.0) {
                    member.push((way.id.0, nodes()));
                }
                if query.matches(&way.tags) {
                    let closed = way.nodes.len() >= 4 && way.nodes.first() == way.nodes.last();
                    let tag = |key: &str| way.tags.get(key).map(|value| value.as_str());
                    let area = closed
                        && tag("area") != Some("no")
                        && (tag("highway").is_none() || tag("area") == Some("yes"));
                    matched.push(WayCandidate {
                        id: way.id.0,
                        tags: query.kept_tags(&way.tags),
                        nodes: nodes(),
                        area,
                    });
                }
            }
            (matched, member)
        },
        |(matched, member)| {
            ways.extend(matched);
            member_nodes.extend(member);
        },
        &mut |_| {},
    )?;

    let needed = IdIndex::new(
        ways.iter()
            .flat_map(|way| way.nodes.iter().copied())
            .chain(member_nodes.values().flatten().copied())
            .collect(),
    );
    let mut coords = FxHashMap::<i64, (f64, f64)>::default();
    let mut features = Vec::new();
    source.read_pass(
        ObjectKind::Node,
        |objects| {
            let mut points = Vec::new();
            let mut positions = Vec::new();
            for object in objects {
                let OsmObj::Node(node) = object else {
                    continue;
                };
                if needed.contains(node.id.0) {
                    positions.push((node.id.0, (node.lon(), node.lat())));
                }
                if query.matches(&node.tags) {
                    points.push(OsmFeature {
                        id: format!("node/{}", node.id.0),
                        tags: query.kept_tags(&node.tags),
                        geometry: OsmFeatureGeometry::Point(node.lon(), node.lat()),
                    });
                }
            }
            (points, positions)
        },
        |(points, positions)| {
            features.extend(points);
            coords.extend(positions);
        },
        &mut |_| {},
    )?;

    let line = |nodes: &[i64]| {
        nodes
            .iter()
            .map(|node| coords.get(node).copied())
            .collect::<Option<Vec<_>>>()
    };
    for way in ways {
        // A way cut by the extract boundary keeps its nodes inside; an area
        // with missing nodes is dropped, a line keeps what is present.
        let geometry = if way.area {
            match line(&way.nodes) {
                Some(ring) => OsmFeatureGeometry::Area {
                    outer: vec![ring],
                    inner: Vec::new(),
                },
                None => continue,
            }
        } else {
            let points = way
                .nodes
                .iter()
                .filter_map(|node| coords.get(node).copied())
                .collect::<Vec<_>>();
            if points.is_empty() {
                continue;
            }
            OsmFeatureGeometry::Line(points)
        };
        features.push(OsmFeature {
            id: format!("way/{}", way.id),
            tags: way.tags,
            geometry,
        });
    }

    let mut incomplete = Vec::new();
    let rings = |way_ids: &[i64]| -> Option<Vec<Vec<(f64, f64)>>> {
        let ways = way_ids
            .iter()
            .map(|id| member_nodes.get(id).cloned())
            .collect::<Option<Vec<_>>>()?;
        close_rings(ways)?
            .iter()
            .map(|ring| line(ring))
            .collect::<Option<Vec<_>>>()
    };
    for relation in relations {
        match (rings(&relation.outer), rings(&relation.inner)) {
            (Some(outer), Some(inner)) if !outer.is_empty() => features.push(OsmFeature {
                id: format!("relation/{}", relation.id),
                tags: relation.tags,
                geometry: OsmFeatureGeometry::Area { outer, inner },
            }),
            _ => incomplete.push(relation.id),
        }
    }
    Ok(OsmFeatureScan {
        features,
        incomplete_relations: incomplete,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pbf::ObjectList;
    use crate::test_util::{TempDir, osm_node, osm_way, write_pbf};
    use osmpbfreader::{OsmId, Ref, Relation, RelationId, WayId};

    fn multipolygon(id: i64, members: &[(i64, &str)], tags: &[(&str, &str)]) -> OsmObj {
        OsmObj::Relation(Relation {
            id: RelationId(id),
            tags: crate::test_util::tags(tags),
            refs: members
                .iter()
                .map(|(way, role)| Ref {
                    member: OsmId::Way(WayId(*way)),
                    role: (*role).into(),
                })
                .collect(),
        })
    }

    /// A square building, a school node, a park multipolygon of two outer
    /// halves with a hole, and an open footway.
    fn fixture() -> Vec<OsmObj> {
        let square = [(0, 0), (0, 1000), (1000, 1000), (1000, 0)];
        let mut objects = Vec::new();
        for (index, (x, y)) in square.iter().enumerate() {
            objects.push(osm_node(
                1 + index as i64,
                65_000_000 + x,
                532_000_000 + y,
                &[],
            ));
        }
        objects.push(osm_node(
            10,
            65_005_000,
            532_005_000,
            &[("amenity", "school"), ("name", "De Wiekslag")],
        ));
        // Park corners 20..=25 and hole corners 30..=33.
        let park = [
            (0, 0),
            (0, 20_000),
            (10_000, 20_000),
            (20_000, 20_000),
            (20_000, 0),
            (10_000, 0),
        ];
        for (index, (x, y)) in park.iter().enumerate() {
            objects.push(osm_node(
                20 + index as i64,
                65_100_000 + x,
                532_100_000 + y,
                &[],
            ));
        }
        for (index, (x, y)) in [(2000, 2000), (2000, 4000), (4000, 4000), (4000, 2000)]
            .iter()
            .enumerate()
        {
            objects.push(osm_node(
                30 + index as i64,
                65_100_000 + x,
                532_100_000 + y,
                &[],
            ));
        }
        objects.push(osm_way(
            100,
            &[1, 2, 3, 4, 1],
            &[
                ("building", "house"),
                ("building:levels", "2"),
                ("ref:bag", "x"),
            ],
        ));
        objects.push(osm_way(101, &[20, 21, 22], &[]));
        objects.push(osm_way(102, &[22, 23, 24, 25, 20], &[]));
        objects.push(osm_way(103, &[30, 31, 32, 33, 30], &[]));
        objects.push(osm_way(104, &[1, 3], &[("highway", "footway")]));
        objects.push(multipolygon(
            200,
            &[(101, "outer"), (102, "outer"), (103, "inner")],
            &[("type", "multipolygon"), ("leisure", "park")],
        ));
        objects.push(multipolygon(
            201,
            &[(999, "outer")],
            &[("type", "multipolygon"), ("leisure", "park")],
        ));
        objects
    }

    fn query() -> OsmFeatureQuery {
        OsmFeatureQuery {
            filters: [
                "building",
                "amenity=school,kindergarten",
                "leisure=park",
                "highway",
            ]
            .iter()
            .map(|text| OsmTagFilter::parse(text).unwrap())
            .collect(),
            keep_tags: vec!["building:levels".into(), "name".into()],
        }
    }

    fn check(scan: &OsmFeatureScan) {
        let ids = scan
            .features
            .iter()
            .map(|feature| feature.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["node/10", "way/100", "way/104", "relation/200"]);
        assert_eq!(scan.incomplete_relations, [201]);
        let building = &scan.features[1];
        assert_eq!(
            building.tags,
            [
                ("building".to_string(), "house".to_string()),
                ("building:levels".into(), "2".into())
            ]
        );
        assert!(
            matches!(&building.geometry, OsmFeatureGeometry::Area { outer, inner }
            if outer.len() == 1 && outer[0].len() == 5 && inner.is_empty())
        );
        assert!(
            matches!(&scan.features[2].geometry, OsmFeatureGeometry::Line(line) if line.len() == 2)
        );
        let OsmFeatureGeometry::Area { outer, inner } = &scan.features[3].geometry else {
            panic!("park is an area");
        };
        assert_eq!((outer.len(), inner.len()), (1, 1));
        assert_eq!(outer[0].len(), 7);
        assert_eq!(scan.features[0].tag("name"), Some("De Wiekslag"));
    }

    #[test]
    fn scans_points_ways_and_multipolygons() {
        check(&scan_features(&mut ObjectList(fixture()), &query()).unwrap());
    }

    #[test]
    fn scans_a_pbf_file() {
        let dir = TempDir::new("osm-features");
        let path = dir.join("fixture.osm.pbf");
        write_pbf(&path, &fixture());
        check(&scan_osm_features(&path, &query()).unwrap());
    }

    #[test]
    fn parses_tag_filters() {
        let filter = OsmTagFilter::parse("shop=supermarket, convenience").unwrap();
        assert_eq!(filter.values, ["supermarket", "convenience"]);
        assert!(filter.matches(Some("convenience")));
        assert!(!filter.matches(Some("bakery")));
        let any = OsmTagFilter::parse("building").unwrap();
        assert!(any.matches(Some("yes")) && !any.matches(Some("no")) && !any.matches(None));
        assert!(OsmTagFilter::parse("=x").is_err());
    }
}
