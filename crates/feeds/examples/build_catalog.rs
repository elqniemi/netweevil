//! Builds the catalogue file that is compiled into NetWeevil.
//!
//! `scripts/build_feed_catalog.sh` downloads the four sources and runs this.
//! The same sources give the same file.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use netweevil_feeds::{
    CatalogRevision, SourceFiles, build_catalog, encode_catalog, read_feed_files,
};

const USAGE: &str = "usage: build_catalog --transitous <tar.gz> --atlas <tar.gz> \
--mobility-database <csv> --mobility-database-date <YYYY-MM-DD> \
--licenses <json> --licenses-date <YYYY-MM-DD> --out <catalog.json.gz>";

fn main() -> Result<()> {
    let mut options = BTreeMap::new();
    let mut arguments = std::env::args().skip(1);
    while let Some(name) = arguments.next() {
        let Some(value) = arguments.next() else {
            bail!("{USAGE}");
        };
        options.insert(name, value);
    }
    let option = |name: &str| options.get(name).cloned().context(USAGE);
    let open = |name: &str| -> Result<File> {
        let path = option(name)?;
        File::open(&path).with_context(|| format!("opening {path}"))
    };

    let transitous = read_feed_files(open("--transitous")?, ".json")?;
    let atlas = read_feed_files(open("--atlas")?, ".dmfr.json")?;
    let catalog = build_catalog(&SourceFiles {
        regions: transitous.files,
        atlas: atlas.files,
        mobility_database: fs::read_to_string(option("--mobility-database")?)?,
        licenses: fs::read_to_string(option("--licenses")?)?,
        revision: CatalogRevision {
            transitous: transitous
                .commit
                .context("the Transitous archive has no commit id")?,
            transitland_atlas: atlas.commit.context("the Atlas archive has no commit id")?,
            mobility_database: option("--mobility-database-date")?,
            licenses: option("--licenses-date")?,
            date: transitous
                .date
                .context("the Transitous archive has no date")?,
        },
    })?;
    let bytes = encode_catalog(&catalog)?;
    let out = PathBuf::from(option("--out")?);
    fs::write(&out, &bytes).with_context(|| format!("writing {}", out.display()))?;

    let usable = catalog.feeds.iter().filter(|feed| feed.is_usable()).count();
    println!(
        "{}: {} bytes, {} regions, {} feeds, {usable} usable timetables, {}",
        out.display(),
        bytes.len(),
        catalog.regions.len(),
        catalog.feeds.len(),
        catalog.revision
    );
    for diagnostic in &catalog.diagnostics {
        println!("  {}: {}", diagnostic.at, diagnostic.message);
    }
    Ok(())
}
