//! Prints where the bytes of a dataset's bundles are: per section of each
//! file, and per array once loaded.
//!
//! ```text
//! cargo run --release -p netweevil-persist --example bundle_sizes -- \
//!     topology.bin acceleration.bin [metric.bin]
//! ```

use std::path::Path;

use anyhow::Result;
use netweevil_persist::{
    bundle_section_sizes, read_acceleration_bundle, read_compiled_profile_bundle,
    read_topology_bundle,
};

const TOPOLOGY_SECTIONS: &[&str] = &[
    "tag",
    "header (names, restrictions, regions)",
    "nodes",
    "node grid header",
    "node grid cells",
    "node grid ids",
    "edges",
    "edge way ids",
    "edge ascents",
    "edge descents",
    "edge feature rows",
    "edge source directions",
    "profile attribute rows",
    "edge profile row index",
    "edge name index",
    "vehicle restrictions",
    "vehicle restriction edges",
    "vehicle restriction rows",
    "node first out",
    "node edge order",
    "edge transition first out",
    "edge transition edges",
    "node components",
    "edge components",
];

const ACCELERATION_SECTIONS: &[&str] = &[
    "tag",
    "header",
    "offset width flag",
    "edge order",
    "edge rank",
    "upward first out",
    "upward head",
    "downward first in",
    "downward tail",
    "downward first out",
    "downward head",
];

const PROFILE_SECTIONS: &[&str] = &["tag", "header", "edge metrics"];

fn megabytes(bytes: u64) -> f64 {
    bytes as f64 / (1 << 20) as f64
}

fn print_sections(path: &Path, names: &[&str]) -> Result<()> {
    let sections = bundle_section_sizes(path)?;
    println!(
        "{} ({:.1} MB, {} sections)",
        path.display(),
        megabytes(std::fs::metadata(path)?.len()),
        sections.len()
    );
    for (index, section) in sections.iter().enumerate() {
        if section.stored_bytes < 64 * 1024 {
            continue;
        }
        println!(
            "  {index:>3} {:<34} stored {:>8.2} MB  inflated {:>8.2} MB{}",
            names.get(index).copied().unwrap_or("(later section)"),
            megabytes(section.stored_bytes),
            megabytes(section.inflated_bytes),
            if section.raw { "  raw" } else { "" }
        );
    }
    Ok(())
}

fn row(name: &str, len: usize, width: usize) {
    println!(
        "  {name:<34} {len:>10} x {width:>2} = {:>8.2} MB",
        megabytes((len * width) as u64)
    );
}

fn main() -> Result<()> {
    for path in std::env::args().skip(1) {
        let path = Path::new(&path);
        let tag = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if tag.starts_with("topology") {
            print_sections(path, TOPOLOGY_SECTIONS)?;
            let bundle = read_topology_bundle(path)?;
            let layers = &bundle.edge_layers;
            let edges = layers.routing.len();
            println!("  loaded:");
            row("nodes (lon, lat, z)", bundle.nodes.len(), 24);
            if let Some(index) = &bundle.spatial_index {
                row("node spatial index cells", index.cells.len(), 8);
                row("node spatial index ids", index.node_ids.len(), 4);
            }
            row("routing edges", edges, 20);
            row("edge way ids", layers.source_way_ids.len(), 8);
            row(
                "edge ascents and descents",
                layers.ascent_m.len() + layers.descent_m.len(),
                4,
            );
            row("edge feature rows", layers.feature_rows.len(), 4);
            row("edge source directions", layers.source_directions.len(), 1);
            row(
                "edge profile row index",
                layers.profile_row_index().len(),
                4,
            );
            row("edge name index", layers.name_indexes.len(), 4);
            let ebt = &bundle.edge_based_topology;
            row("node first out", ebt.node_first_out.len(), 4);
            row("node edge order", ebt.node_edge_order.len(), 4);
            row(
                "edge transition first out",
                ebt.edge_transition_first_out.len(),
                4,
            );
            row("edge transition edges", ebt.edge_transition_edges.len(), 4);
            row("node components", bundle.node_component_ids.len(), 4);
            row("edge components", bundle.edge_component_ids.len(), 4);
            row("node admin areas", bundle.regions.node_admin_area.len(), 4);
            row("node timezones", bundle.regions.node_timezone.len(), 4);
            row(
                "edge grades",
                bundle.elevation.edge_max_uphill_permille.len()
                    + bundle.elevation.edge_max_downhill_permille.len(),
                2,
            );
        } else if tag.starts_with("acceleration") {
            print_sections(path, ACCELERATION_SECTIONS)?;
            let bundle = read_acceleration_bundle(path)?;
            println!("  loaded:");
            row("edge order and rank", bundle.edge_order.len() * 2, 4);
            row(
                "offsets (3 arrays)",
                bundle.upward_first_out.len() * 3,
                if bundle.upward_first_out.is_narrow() {
                    4
                } else {
                    8
                },
            );
            row("upward head", bundle.upward_head.len(), 4);
            row("downward tail", bundle.downward_tail.len(), 4);
            row("downward head", bundle.downward_head.len(), 4);
        } else {
            print_sections(path, PROFILE_SECTIONS)?;
            let bundle = read_compiled_profile_bundle(path)?;
            println!("  loaded:");
            row("edge metrics (time, cost)", bundle.edge_metrics.len(), 16);
            for component in &bundle.components {
                row(
                    &format!("component {}", component.name),
                    component.edge_values.len(),
                    4,
                );
            }
            if let Some(acceleration) = &bundle.acceleration {
                for (name, weights) in [
                    ("cost upward weights", &acceleration.upward_weight),
                    ("cost downward weights", &acceleration.downward_weight),
                    ("time upward weights", &acceleration.time_upward_weight),
                    ("time downward weights", &acceleration.time_downward_weight),
                    (
                        "distance upward weights",
                        &acceleration.distance_upward_weight,
                    ),
                    (
                        "distance downward weights",
                        &acceleration.distance_downward_weight,
                    ),
                ] {
                    row(name, weights.len(), 4);
                }
            }
            if let Some(graph) = bundle.routing_graph() {
                for (name, array) in [
                    ("outgoing offsets", &graph.first_out),
                    ("outgoing edges", &graph.edge_order),
                    ("incoming offsets", &graph.incoming_first_out),
                    ("incoming edges", &graph.incoming_edge_order),
                    ("transition offsets", &graph.transition_first_out),
                    ("transition edges", &graph.transition_edges),
                    (
                        "reverse transition offsets",
                        &graph.reverse_transition_first_out,
                    ),
                    ("reverse transition edges", &graph.reverse_transition_edges),
                    (
                        "reverse transition positions",
                        &graph.reverse_transition_forward,
                    ),
                    ("snapping tree edges", &graph.tree_edges),
                ] {
                    row(name, array.values.len(), 4);
                }
                row("edge costs", graph.edge_costs.values.len(), 8);
                row("transition costs", graph.transition_costs.values.len(), 8);
                row("snapping tree nodes", graph.tree_nodes.values.len(), 48);
                row(
                    "turn time classes",
                    graph.turn_second_classes.values.len(),
                    1,
                );
            }
        }
    }
    Ok(())
}
