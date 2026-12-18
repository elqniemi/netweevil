//! Hierarchy arc positions past 2^32.
//!
//! The arc arrays of a continental hierarchy can hold more than 2^32
//! entries per direction. The fixture is a small hierarchy whose first
//! state, an isolated edge that no route uses, is given 2^32 arcs: every
//! other row then starts past 2^32, and every arc a search relaxes or
//! unpacks has a position that does not fit 32 bits. The arrays are views of
//! a sparse file, so the padding takes neither memory nor disk space.

use std::any::Any;
use std::fs::File;
use std::ops::Range;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::sync::Arc;

use netweevil_core::{Column, CsrOffsets, DatasetAccelerationBundle, MappedFile, TopologyBundle};

use super::fixtures::*;
use crate::engine::{HierarchyArc, with_search_memory};
use crate::{PreparedRoutingEngine, RouteRequest, SearchMemory};

/// Arcs given to the first state.
const PAD: usize = 1 << 32;
const GRID: u32 = 6;
const STEP_DEG: f64 = 0.001;

/// A file of `u32` arrays that each start with [`PAD`] zeros nobody wrote.
struct PaddedArrays {
    file: File,
    path: std::path::PathBuf,
    len: u64,
}

impl PaddedArrays {
    fn create() -> Self {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time works")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("netweevil-wide-offsets-{unique}.bin"));
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("temporary file");
        Self { file, path, len: 0 }
    }

    /// Adds [`PAD`] zeros followed by `values`; returns their bytes in the
    /// file.
    fn add(&mut self, values: &[u32]) -> Range<usize> {
        let start = self.len;
        let data = start + (PAD * 4) as u64;
        self.file
            .write_all_at(bytemuck::cast_slice(values), data)
            .expect("values written");
        let end = data + (values.len() * 4) as u64;
        self.len = end.next_multiple_of(4096);
        start as usize..end as usize
    }

    /// Maps the file, or `None` when the file system stored the zeros.
    fn map(self) -> Option<Arc<MappedFile>> {
        self.file.set_len(self.len).expect("file sized");
        let stored = self.file.metadata().expect("metadata").blocks() * 512;
        let _ = std::fs::remove_file(&self.path);
        if stored > 64 << 20 {
            return None;
        }
        // SAFETY: the file is unlinked and nobody else has it open.
        Some(Arc::new(
            unsafe { MappedFile::map(self.file) }.expect("file mapped"),
        ))
    }
}

fn padded_column(map: &Arc<MappedFile>, bytes: Range<usize>) -> Column<u32> {
    let owner: Arc<dyn Any + Send + Sync> = map.clone();
    // SAFETY: the bytes lie in the map that `owner` keeps alive, and the
    // file behind it is never written again.
    unsafe { Column::from_shared(owner, &map[bytes]) }.expect("aligned u32 values")
}

/// Offsets with the rows after the first moved up by [`PAD`].
fn padded_offsets(offsets: &CsrOffsets) -> CsrOffsets {
    let wide = (0..offsets.len())
        .map(|row| match row {
            0 => 0,
            _ => (offsets.at(row) + PAD) as u64,
        })
        .collect::<Vec<_>>();
    let padded = CsrOffsets::from_wide(wide);
    assert!(!padded.is_narrow());
    padded
}

/// A street grid behind an isolated first edge, with uneven costs.
fn island_and_grid() -> (TopologyBundle, Vec<f64>) {
    let mut nodes = (0..GRID * GRID)
        .map(|id| {
            (
                6.0 + f64::from(id % GRID) * STEP_DEG,
                53.0 + f64::from(id / GRID) * STEP_DEG,
            )
        })
        .collect::<Vec<_>>();
    nodes.extend([(6.5, 53.5), (6.501, 53.5)]);
    let mut edges = vec![edge(0, GRID * GRID, GRID * GRID + 1, 99, 70)];
    let mut costs = vec![9.0];
    let mut block = 0_u32;
    for id in 0..GRID * GRID {
        let neighbours = [
            (id % GRID + 1 < GRID).then_some(id + 1),
            (id / GRID + 1 < GRID).then_some(id + GRID),
        ];
        for neighbour in neighbours.into_iter().flatten() {
            for (from, to) in [(id, neighbour), (neighbour, id)] {
                let edge_id = edges.len() as u32;
                edges.push(edge(
                    edge_id,
                    from,
                    to,
                    100 + i64::from(block),
                    60 + block * 37 % 91,
                ));
                costs.push(5.0 + f64::from((block * 53 + edge_id * 7) % 29));
            }
            block += 1;
        }
    }
    (topology("wide-offsets", &nodes, &edges), costs)
}

fn grid_point(id: &str, x: u32, y: u32) -> crate::LabeledPoint {
    point(
        id,
        6.0 + f64::from(x) * STEP_DEG,
        53.0 + f64::from(y) * STEP_DEG,
    )
}

/// Routes with geometry and a matrix on `engine`, as one JSON document.
fn results(engine: &PreparedRoutingEngine) -> serde_json::Value {
    let corners = [(0, 0), (5, 5), (0, 5), (5, 0), (2, 3), (4, 1)];
    let mut routes = Vec::new();
    for &(from_x, from_y) in &corners {
        for &(to_x, to_y) in &corners {
            if (from_x, from_y) == (to_x, to_y) {
                continue;
            }
            let request = RouteRequest {
                returns: full_geometry(),
                ..route_request(
                    "route",
                    grid_point("from", from_x, from_y),
                    grid_point("to", to_x, to_y),
                )
            };
            routes.push(engine.execute_route(&request).expect("route"));
        }
    }
    let points = |name: &str| {
        point_set(
            corners
                .iter()
                .enumerate()
                .map(|(index, &(x, y))| grid_point(&format!("{name}{index}"), x, y))
                .collect(),
        )
    };
    let matrix = engine
        .execute_matrix(&points("o"), &points("d"))
        .expect("matrix");
    assert_eq!(matrix.succeeded_count, corners.len() * corners.len());
    serde_json::json!({"routes": routes, "matrix": matrix})
}

#[test]
fn routes_on_arc_positions_past_32_bits_match_the_narrow_hierarchy() {
    let (topology, costs) = island_and_grid();
    let (narrow, metrics) = build_test_cch(&topology, &metrics(&costs));
    // The island edge is the first state and has no arcs of its own.
    assert_eq!(narrow.edge_order[0], 0);
    assert!(narrow.upward_range(0).is_empty());
    assert!(narrow.downward_range(0).is_empty());
    assert!(narrow.downward_out_range(0).is_empty());
    let compiled = metrics.acceleration.as_ref().expect("customized weights");

    let mut file = PaddedArrays::create();
    let arcs = [
        &narrow.upward_head,
        &narrow.downward_tail,
        &narrow.downward_head,
    ]
    .map(|values| file.add(values));
    let weights = [
        &compiled.upward_weight,
        &compiled.downward_weight,
        &compiled.time_upward_weight,
        &compiled.time_downward_weight,
        &compiled.distance_upward_weight,
        &compiled.distance_downward_weight,
    ]
    .map(|values| (!values.is_empty()).then(|| file.add(values)));
    let Some(map) = file.map() else {
        eprintln!("skipped: the temporary directory does not keep sparse files");
        return;
    };
    let [upward_head, downward_tail, downward_head] = arcs.map(|bytes| padded_column(&map, bytes));
    let wide = Arc::new(DatasetAccelerationBundle {
        upward_first_out: padded_offsets(&narrow.upward_first_out),
        upward_head,
        downward_first_in: padded_offsets(&narrow.downward_first_in),
        downward_tail,
        downward_first_out: padded_offsets(&narrow.downward_first_out),
        downward_head,
        ..(*narrow).clone()
    });
    wide.validate().expect("consistent hierarchy");
    assert!(wide.upward_head.len() > u32::MAX as usize);

    let mut wide_metrics = metrics.clone();
    wide_metrics.metric_key = "wide-offsets".into();
    let wide_compiled = wide_metrics.acceleration.as_mut().expect("weights");
    wide_compiled.cost_weights_overflow = Some(false);
    let [up, down, time_up, time_down, distance_up, distance_down] =
        weights.map(|bytes| bytes.map_or_else(Column::new, |bytes| padded_column(&map, bytes)));
    wide_compiled.upward_weight = up;
    wide_compiled.downward_weight = down;
    wide_compiled.time_upward_weight = time_up;
    wide_compiled.time_downward_weight = time_down;
    wide_compiled.distance_upward_weight = distance_up;
    wide_compiled.distance_downward_weight = distance_down;

    // Every arc of the padded hierarchy sits `PAD` positions further on.
    for tail in 1..narrow.state_count() as u32 {
        for position in narrow.upward_range(tail as usize) {
            let head = narrow.upward_head[position];
            let arc = HierarchyArc::between(&wide, tail, head).expect("upward arc");
            assert_eq!(arc.position, position + PAD);
        }
    }
    for head in 1..narrow.state_count() as u32 {
        for position in narrow.downward_range(head as usize) {
            let tail = narrow.downward_tail[position];
            let arc = HierarchyArc::between(&wide, tail, head).expect("downward arc");
            assert_eq!(arc.position, position + PAD);
        }
    }

    let topology = Arc::new(topology);
    let engine = |metrics, hierarchy| {
        PreparedRoutingEngine::new(topology.clone(), Arc::new(metrics), Some(hierarchy))
            .expect("accelerated engine builds")
    };
    // The dense unpack table cannot hold these positions, so even the dense
    // setting unpacks through the cache.
    for mode in [SearchMemory::Dense, SearchMemory::Sparse] {
        let (expected, found) = with_search_memory(mode, || {
            let narrow_engine = engine(metrics.clone(), narrow.clone());
            let wide_engine = engine(wide_metrics.clone(), wide.clone());
            (results(&narrow_engine), results(&wide_engine))
        });
        assert_eq!(found, expected);
    }
}
