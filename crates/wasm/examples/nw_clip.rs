//! Cuts a rectangle out of an OpenStreetMap PBF file, the way the browser
//! app does before importing a drawn area:
//!
//! ```text
//! nw_clip <source.osm.pbf> <output.osm.pbf> <west> <south> <east> <north> [--network-only]
//! ```

use std::path::Path;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let network_only = args.iter().any(|arg| arg == "--network-only");
    let args: Vec<String> = args
        .into_iter()
        .filter(|arg| arg != "--network-only")
        .collect();
    let [source, output, west, south, east, north] = args.as_slice() else {
        anyhow::bail!(
            "usage: nw_clip <source> <output> <west> <south> <east> <north> [--network-only]"
        );
    };
    let bbox = [west.parse()?, south.parse()?, east.parse()?, north.parse()?];
    let summary = netweevil_wasm::clip::clip_pbf(
        Path::new(source),
        Path::new(output),
        bbox,
        network_only,
        &|message, percent| eprintln!("{percent:5.1}% {message}"),
    )?;
    println!(
        "{} nodes, {} ways, {} relations, {} bytes",
        summary.nodes, summary.ways, summary.relations, summary.bytes
    );
    Ok(())
}
