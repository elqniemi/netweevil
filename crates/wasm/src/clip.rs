//! Cuts a rectangle out of an OpenStreetMap PBF file.
//!
//! The browser app uses this to import part of an extract that is too large
//! to import whole. The result keeps every way that has a node inside the
//! rectangle, whole (so no road ends at the rectangle's edge mid-segment),
//! every node those ways use, and every relation that refers to a kept way
//! (turn restrictions). The file is read twice and never held in memory:
//! what is remembered between the passes is the ids of the kept objects.

use std::cell::Cell;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::rc::Rc;

use anyhow::{Context, Result, bail};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use osmpbfreader::{Node, OsmId, OsmObj, OsmPbfReader, Relation, Tags, Way};

/// What a clip kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct ClipSummary {
    pub nodes: u64,
    pub ways: u64,
    pub relations: u64,
    /// Size of the written file.
    pub bytes: u64,
}

/// Rectangle in degrees: west, south, east, north.
pub type Bbox = [f64; 4];

/// Entities per written block, the size common writers use.
const BLOCK_ENTITIES: usize = 8000;

struct Counting<R> {
    inner: R,
    read: Rc<Cell<u64>>,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(buf)?;
        self.read.set(self.read.get() + count as u64);
        Ok(count)
    }
}

fn open(path: &Path, read: &Rc<Cell<u64>>) -> Result<OsmPbfReader<Counting<BufReader<File>>>> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    Ok(OsmPbfReader::new(Counting {
        inner: BufReader::with_capacity(1 << 20, file),
        read: Rc::clone(read),
    }))
}

fn sorted(mut ids: Vec<i64>) -> Vec<i64> {
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn contains(ids: &[i64], id: i64) -> bool {
    ids.binary_search(&id).is_ok()
}

/// Whether a way belongs to the travel network: roads and paths, ferries,
/// and the platforms transit stops attach to.
fn is_network_way(tags: &Tags) -> bool {
    tags.contains_key("highway")
        || tags.contains("route", "ferry")
        || tags.contains("railway", "platform")
        || tags.contains("public_transport", "platform")
}

/// Writes the part of `source` inside `bbox` to `output`. With
/// `network_only`, ways that are not part of the travel network (buildings,
/// land use, waterways) are left out, which makes a much smaller file that
/// imports to the same network. `progress` gets a short message and the
/// share done, 0 to 100.
pub fn clip_pbf(
    source: &Path,
    output: &Path,
    bbox: Bbox,
    network_only: bool,
    progress: &dyn Fn(&str, f64),
) -> Result<ClipSummary> {
    let [west, south, east, north] = bbox;
    if !(west < east && south < north) {
        bail!("the area is empty: west must be less than east and south less than north");
    }
    let to_decimicro = |degrees: f64| (degrees * 1e7).round().clamp(-1.8e9, 1.8e9) as i32;
    let (west, south, east, north) = (
        to_decimicro(west),
        to_decimicro(south),
        to_decimicro(east),
        to_decimicro(north),
    );
    let total = std::fs::metadata(source)
        .with_context(|| format!("reading {}", source.display()))?
        .len()
        .max(1);
    let read = Rc::new(Cell::new(0_u64));
    let report = |message: &str, pass: f64, read: &Cell<u64>, objects: u64| {
        if objects.is_multiple_of(500_000) {
            let share = (read.get() as f64 / total as f64).min(1.0);
            progress(message, (pass + share) * 50.0);
        }
    };

    // First pass: which nodes are inside, which ways touch them, which
    // relations refer to those ways.
    let mut inside: Vec<i64> = Vec::new();
    let mut inside_sorted = false;
    let mut needed: Vec<i64> = Vec::new();
    let mut ways: Vec<i64> = Vec::new();
    let mut ways_sorted = false;
    let mut relations: Vec<i64> = Vec::new();
    let mut objects = 0_u64;
    let mut reader = open(source, &read)?;
    for object in reader.iter() {
        let object = object.context("reading the OpenStreetMap file")?;
        objects += 1;
        report("Finding the roads in the area", 0.0, &read, objects);
        match object {
            OsmObj::Node(node) => {
                if node.decimicro_lon >= west
                    && node.decimicro_lon <= east
                    && node.decimicro_lat >= south
                    && node.decimicro_lat <= north
                {
                    inside.push(node.id.0);
                }
            }
            OsmObj::Way(way) => {
                if !inside_sorted {
                    inside = sorted(std::mem::take(&mut inside));
                    inside_sorted = true;
                }
                if (!network_only || is_network_way(&way.tags))
                    && way.nodes.iter().any(|node| contains(&inside, node.0))
                {
                    ways.push(way.id.0);
                    needed.extend(way.nodes.iter().map(|node| node.0));
                }
            }
            OsmObj::Relation(relation) => {
                if !ways_sorted {
                    ways = sorted(std::mem::take(&mut ways));
                    ways_sorted = true;
                }
                let touches = relation.refs.iter().any(|member| match member.member {
                    OsmId::Way(way) => contains(&ways, way.0),
                    _ => false,
                });
                if touches {
                    relations.push(relation.id.0);
                }
            }
        }
    }
    drop(reader);
    let ways = sorted(ways);
    let relations = sorted(relations);
    if !network_only {
        needed.extend_from_slice(&inside);
    }
    drop(inside);
    let needed = sorted(needed);
    if ways.is_empty() {
        bail!(
            "the area contains no roads or paths of this file; draw it over the part the file covers"
        );
    }

    // Second pass: copy what was kept.
    read.set(0);
    let file = File::create(output).with_context(|| format!("creating {}", output.display()))?;
    let mut writer = PbfWriter::new(BufWriter::with_capacity(1 << 20, file));
    writer.header([west, south, east, north])?;
    let mut summary = ClipSummary {
        nodes: 0,
        ways: 0,
        relations: 0,
        bytes: 0,
    };
    let mut objects = 0_u64;
    let mut reader = open(source, &read)?;
    for object in reader.iter() {
        let object = object.context("reading the OpenStreetMap file")?;
        objects += 1;
        report("Writing the area", 1.0, &read, objects);
        match object {
            OsmObj::Node(node) => {
                if contains(&needed, node.id.0) {
                    summary.nodes += 1;
                    writer.node(node)?;
                }
            }
            OsmObj::Way(way) => {
                if contains(&ways, way.id.0) {
                    summary.ways += 1;
                    writer.way(way)?;
                }
            }
            OsmObj::Relation(relation) => {
                if contains(&relations, relation.id.0) {
                    summary.relations += 1;
                    writer.relation(relation)?;
                }
            }
        }
    }
    summary.bytes = writer.finish()?;
    progress("Area written", 100.0);
    Ok(summary)
}

// --- Protocol buffer encoding ---------------------------------------------------

fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

fn field_varint(out: &mut Vec<u8>, field: u32, value: u64) {
    varint(out, u64::from(field << 3));
    varint(out, value);
}

fn field_bytes(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    varint(out, u64::from((field << 3) | 2));
    varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

/// The strings of one block. Index 0 is the empty string, as the format requires.
#[derive(Default)]
struct StringTable {
    index: std::collections::HashMap<String, u32>,
    strings: Vec<String>,
}

impl StringTable {
    fn id(&mut self, value: &str) -> u32 {
        if let Some(id) = self.index.get(value) {
            return *id;
        }
        let id = self.strings.len() as u32 + 1;
        self.strings.push(value.to_string());
        self.index.insert(value.to_string(), id);
        id
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        field_bytes(&mut out, 1, b"");
        for value in &self.strings {
            field_bytes(&mut out, 1, value.as_bytes());
        }
        out
    }
}

enum Pending {
    None,
    Nodes(Vec<Node>),
    Ways(Vec<Way>),
    Relations(Vec<Relation>),
}

struct PbfWriter<W: Write> {
    out: W,
    written: u64,
    pending: Pending,
}

impl<W: Write> PbfWriter<W> {
    fn new(out: W) -> Self {
        Self {
            out,
            written: 0,
            pending: Pending::None,
        }
    }

    fn blob(&mut self, kind: &str, raw: &[u8]) -> Result<()> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(6));
        encoder.write_all(raw)?;
        let compressed = encoder.finish()?;
        let mut blob = Vec::with_capacity(compressed.len() + 16);
        field_varint(&mut blob, 2, raw.len() as u64);
        field_bytes(&mut blob, 3, &compressed);
        let mut header = Vec::new();
        field_bytes(&mut header, 1, kind.as_bytes());
        field_varint(&mut header, 3, blob.len() as u64);
        self.out.write_all(&(header.len() as u32).to_be_bytes())?;
        self.out.write_all(&header)?;
        self.out.write_all(&blob)?;
        self.written += 4 + header.len() as u64 + blob.len() as u64;
        Ok(())
    }

    fn header(&mut self, [west, south, east, north]: [i32; 4]) -> Result<()> {
        let nano = |decimicro: i32| zigzag(i64::from(decimicro) * 100);
        let mut bbox = Vec::new();
        field_varint(&mut bbox, 1, nano(west));
        field_varint(&mut bbox, 2, nano(east));
        field_varint(&mut bbox, 3, nano(north));
        field_varint(&mut bbox, 4, nano(south));
        let mut block = Vec::new();
        field_bytes(&mut block, 1, &bbox);
        field_bytes(&mut block, 4, b"OsmSchema-V0.6");
        field_bytes(&mut block, 4, b"DenseNodes");
        field_bytes(&mut block, 16, b"netweevil");
        self.blob("OSMHeader", &block)
    }

    fn node(&mut self, node: Node) -> Result<()> {
        if !matches!(self.pending, Pending::Nodes(_)) {
            self.flush()?;
            self.pending = Pending::Nodes(Vec::with_capacity(BLOCK_ENTITIES));
        }
        if let Pending::Nodes(nodes) = &mut self.pending {
            nodes.push(node);
            if nodes.len() >= BLOCK_ENTITIES {
                self.flush()?;
            }
        }
        Ok(())
    }

    fn way(&mut self, way: Way) -> Result<()> {
        if !matches!(self.pending, Pending::Ways(_)) {
            self.flush()?;
            self.pending = Pending::Ways(Vec::with_capacity(BLOCK_ENTITIES));
        }
        if let Pending::Ways(ways) = &mut self.pending {
            ways.push(way);
            if ways.len() >= BLOCK_ENTITIES {
                self.flush()?;
            }
        }
        Ok(())
    }

    fn relation(&mut self, relation: Relation) -> Result<()> {
        if !matches!(self.pending, Pending::Relations(_)) {
            self.flush()?;
            self.pending = Pending::Relations(Vec::with_capacity(BLOCK_ENTITIES));
        }
        if let Pending::Relations(relations) = &mut self.pending {
            relations.push(relation);
            if relations.len() >= BLOCK_ENTITIES {
                self.flush()?;
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        let mut strings = StringTable::default();
        let group = match std::mem::replace(&mut self.pending, Pending::None) {
            Pending::None => return Ok(()),
            Pending::Nodes(nodes) if nodes.is_empty() => return Ok(()),
            Pending::Ways(ways) if ways.is_empty() => return Ok(()),
            Pending::Relations(relations) if relations.is_empty() => return Ok(()),
            Pending::Nodes(nodes) => dense_group(&nodes, &mut strings),
            Pending::Ways(ways) => way_group(&ways, &mut strings),
            Pending::Relations(relations) => relation_group(&relations, &mut strings),
        };
        let mut block = Vec::with_capacity(group.len() + 1024);
        field_bytes(&mut block, 1, &strings.encode());
        field_bytes(&mut block, 2, &group);
        self.blob("OSMData", &block)
    }

    fn finish(mut self) -> Result<u64> {
        self.flush()?;
        self.out.flush()?;
        Ok(self.written)
    }
}

fn packed(values: impl Iterator<Item = u64>) -> Vec<u8> {
    let mut out = Vec::new();
    for value in values {
        varint(&mut out, value);
    }
    out
}

fn deltas(values: impl Iterator<Item = i64>) -> Vec<u8> {
    let mut previous = 0_i64;
    packed(values.map(|value| {
        let delta = value - previous;
        previous = value;
        zigzag(delta)
    }))
}

fn tag_ids(tags: &Tags, strings: &mut StringTable) -> (Vec<u8>, Vec<u8>) {
    let keys: Vec<u64> = tags
        .iter()
        .map(|(key, _)| u64::from(strings.id(key)))
        .collect();
    let values: Vec<u64> = tags
        .iter()
        .map(|(_, value)| u64::from(strings.id(value)))
        .collect();
    (packed(keys.into_iter()), packed(values.into_iter()))
}

/// Nodes as a `DenseNodes` group at the default granularity (100 nanodegrees).
fn dense_group(nodes: &[Node], strings: &mut StringTable) -> Vec<u8> {
    let mut keys_values = Vec::new();
    let mut any_tags = false;
    for node in nodes {
        for (key, value) in node.tags.iter() {
            any_tags = true;
            varint(&mut keys_values, u64::from(strings.id(key)));
            varint(&mut keys_values, u64::from(strings.id(value)));
        }
        varint(&mut keys_values, 0);
    }
    let mut dense = Vec::new();
    field_bytes(&mut dense, 1, &deltas(nodes.iter().map(|node| node.id.0)));
    field_bytes(
        &mut dense,
        8,
        &deltas(nodes.iter().map(|node| i64::from(node.decimicro_lat))),
    );
    field_bytes(
        &mut dense,
        9,
        &deltas(nodes.iter().map(|node| i64::from(node.decimicro_lon))),
    );
    if any_tags {
        field_bytes(&mut dense, 10, &keys_values);
    }
    let mut group = Vec::new();
    field_bytes(&mut group, 2, &dense);
    group
}

fn way_group(ways: &[Way], strings: &mut StringTable) -> Vec<u8> {
    let mut group = Vec::new();
    for way in ways {
        let (keys, values) = tag_ids(&way.tags, strings);
        let mut message = Vec::new();
        field_varint(&mut message, 1, way.id.0 as u64);
        field_bytes(&mut message, 2, &keys);
        field_bytes(&mut message, 3, &values);
        field_bytes(
            &mut message,
            8,
            &deltas(way.nodes.iter().map(|node| node.0)),
        );
        field_bytes(&mut group, 3, &message);
    }
    group
}

fn relation_group(relations: &[Relation], strings: &mut StringTable) -> Vec<u8> {
    let mut group = Vec::new();
    for relation in relations {
        let (keys, values) = tag_ids(&relation.tags, strings);
        let roles: Vec<u64> = relation
            .refs
            .iter()
            .map(|member| u64::from(strings.id(&member.role)))
            .collect();
        let kinds = relation.refs.iter().map(|member| match member.member {
            OsmId::Node(_) => 0_u64,
            OsmId::Way(_) => 1,
            OsmId::Relation(_) => 2,
        });
        let ids = relation.refs.iter().map(|member| member.member.inner_id());
        let mut message = Vec::new();
        field_varint(&mut message, 1, relation.id.0 as u64);
        field_bytes(&mut message, 2, &keys);
        field_bytes(&mut message, 3, &values);
        field_bytes(&mut message, 8, &packed(roles.into_iter()));
        field_bytes(&mut message, 9, &deltas(ids));
        field_bytes(&mut message, 10, &packed(kinds));
        field_bytes(&mut group, 4, &message);
    }
    group
}

#[cfg(test)]
mod tests {
    use super::*;
    use osmpbfreader::{NodeId, Ref, RelationId, WayId};

    fn tags(pairs: &[(&str, &str)]) -> Tags {
        let mut tags = Tags::new();
        for (key, value) in pairs {
            tags.insert((*key).into(), (*value).into());
        }
        tags
    }

    fn node(id: i64, lon: f64, lat: f64) -> Node {
        Node {
            id: NodeId(id),
            tags: if id == 2 {
                tags(&[("highway", "traffic_signals")])
            } else {
                Tags::new()
            },
            decimicro_lat: (lat * 1e7) as i32,
            decimicro_lon: (lon * 1e7) as i32,
        }
    }

    /// A line of five nodes west to east, two ways and a restriction.
    fn write_source(path: &Path) {
        let mut writer = PbfWriter::new(File::create(path).unwrap());
        writer.header([0, 0, 50_000_000, 10_000_000]).unwrap();
        for id in 1..=5 {
            writer.node(node(id, id as f64, 0.5)).unwrap();
        }
        writer.node(node(9, 40.0, 0.5)).unwrap();
        for (id, nodes, name) in [
            (10, vec![1, 2, 3], "West Street"),
            (11, vec![3, 4, 5], "East Street"),
            (12, vec![5, 9], "Far Road"),
        ] {
            writer
                .way(Way {
                    id: WayId(id),
                    tags: tags(&[("highway", "residential"), ("name", name)]),
                    nodes: nodes.into_iter().map(NodeId).collect(),
                })
                .unwrap();
        }
        writer
            .relation(Relation {
                id: RelationId(20),
                tags: tags(&[("type", "restriction"), ("restriction", "no_left_turn")]),
                refs: vec![
                    Ref {
                        member: OsmId::Way(WayId(10)),
                        role: "from".into(),
                    },
                    Ref {
                        member: OsmId::Node(NodeId(3)),
                        role: "via".into(),
                    },
                    Ref {
                        member: OsmId::Way(WayId(11)),
                        role: "to".into(),
                    },
                ],
            })
            .unwrap();
        writer.finish().unwrap();
    }

    fn read_all(path: &Path) -> Vec<OsmObj> {
        OsmPbfReader::new(File::open(path).unwrap())
            .iter()
            .map(|object| object.unwrap())
            .collect()
    }

    #[test]
    fn written_file_reads_back_unchanged() {
        let dir = std::env::temp_dir().join(format!("nw-clip-rt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.osm.pbf");
        write_source(&source);
        let objects = read_all(&source);
        assert_eq!(objects.len(), 6 + 3 + 1);
        let OsmObj::Node(second) = &objects[1] else {
            panic!("expected a node")
        };
        assert_eq!(second.id.0, 2);
        assert_eq!(second.decimicro_lon, 20_000_000);
        assert_eq!(second.decimicro_lat, 5_000_000);
        assert_eq!(
            second.tags.get("highway").map(|v| v.as_str()),
            Some("traffic_signals")
        );
        let OsmObj::Way(way) = &objects[7] else {
            panic!("expected a way")
        };
        assert_eq!(way.nodes, vec![NodeId(3), NodeId(4), NodeId(5)]);
        assert_eq!(
            way.tags.get("name").map(|v| v.as_str()),
            Some("East Street")
        );
        let OsmObj::Relation(relation) = &objects[9] else {
            panic!("expected a relation")
        };
        assert_eq!(relation.refs.len(), 3);
        assert_eq!(relation.refs[1].member, OsmId::Node(NodeId(3)));
        assert_eq!(relation.refs[2].role.as_str(), "to");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn clip_keeps_whole_ways_that_touch_the_area() {
        let dir = std::env::temp_dir().join(format!("nw-clip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.osm.pbf");
        let output = dir.join("area.osm.pbf");
        write_source(&source);
        // Only nodes 1 and 2 are inside; way 10 reaches node 3 outside.
        let summary = clip_pbf(&source, &output, [0.5, 0.0, 2.5, 1.0], false, &|_, _| {}).unwrap();
        assert_eq!((summary.nodes, summary.ways, summary.relations), (3, 1, 1));
        assert_eq!(summary.bytes, std::fs::metadata(&output).unwrap().len());
        let objects = read_all(&output);
        let node_ids: Vec<i64> = objects
            .iter()
            .filter_map(|object| object.node().map(|node| node.id.0))
            .collect();
        assert_eq!(node_ids, vec![1, 2, 3]);
        let way_ids: Vec<i64> = objects
            .iter()
            .filter_map(|object| object.way().map(|way| way.id.0))
            .collect();
        assert_eq!(way_ids, vec![10]);

        let error =
            clip_pbf(&source, &output, [20.0, 5.0, 21.0, 6.0], true, &|_, _| {}).unwrap_err();
        assert!(error.to_string().contains("no roads"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
