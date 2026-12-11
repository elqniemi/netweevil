//! What a workspace keeps about joined feeds: feed sets, realtime sources,
//! link corrections, and link tables that were routed ahead.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use netweevil_transit::{read_packed_transit_transfer_table, write_packed_transit_transfer_table};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::links::{LinkCorrections, PairTable};
use crate::realtime::RealtimeSourceConfig;
use crate::selection::check_feed_ids;

const SCHEMA_VERSION: u32 = 1;

/// A named list of feeds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedSet {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    pub feed_ids: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FeedSetFile {
    schema_version: u32,
    feed_sets: BTreeMap<String, FeedSet>,
}

/// The GTFS Realtime addresses of each feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RealtimeSources {
    pub schema_version: u32,
    pub feeds: BTreeMap<String, Vec<RealtimeSourceConfig>>,
}

impl Default for RealtimeSources {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            feeds: BTreeMap::new(),
        }
    }
}

impl RealtimeSources {
    fn validate(&self) -> Result<()> {
        check_version(self.schema_version)?;
        for (feed_id, sources) in &self.feeds {
            for source in sources {
                source
                    .validate()
                    .with_context(|| format!("realtime sources of feed '{feed_id}'"))?;
            }
        }
        Ok(())
    }
}

/// A feed of a link table, as it was when the table was built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkTableFeed {
    pub feed_id: String,
    pub imported_at: String,
}

/// A link table between two feeds, for one street dataset and profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkTableEntry {
    pub dataset_id: String,
    pub profile_id: String,
    /// The profile document the walks were routed with.
    pub profile: serde_json::Value,
    pub feeds: [LinkTableFeed; 2],
    /// File name in the directory of the tables.
    pub file: String,
    pub created_at: String,
    pub link_count: u64,
    pub max_transfer_distance_m: f64,
}

impl LinkTableEntry {
    fn is_for(&self, other: &Self) -> bool {
        self.dataset_id == other.dataset_id
            && self.profile_id == other.profile_id
            && self.feeds[0].feed_id == other.feeds[0].feed_id
            && self.feeds[1].feed_id == other.feeds[1].feed_id
    }

    /// The feeds are still the ones the table was built from.
    pub fn is_current(&self, imported_at: impl Fn(&str) -> Option<String>) -> bool {
        self.feeds
            .iter()
            .all(|feed| imported_at(&feed.feed_id).as_deref() == Some(&feed.imported_at))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct LinkTableFile {
    schema_version: u32,
    tables: Vec<LinkTableEntry>,
}

fn check_version(version: u32) -> Result<()> {
    ensure!(
        version == SCHEMA_VERSION,
        "schema_version {version} is not supported; this version reads {SCHEMA_VERSION}"
    );
    Ok(())
}

/// The directory with these files. Each is absent until it is needed.
#[derive(Debug, Clone)]
pub struct NetworkStore {
    dir: PathBuf,
}

impl NetworkStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn feed_sets_path(&self) -> PathBuf {
        self.dir.join("feed-sets.json")
    }

    pub fn realtime_sources_path(&self) -> PathBuf {
        self.dir.join("realtime-sources.json")
    }

    pub fn corrections_path(&self) -> PathBuf {
        self.dir.join("link-corrections.json")
    }

    fn link_tables_path(&self) -> PathBuf {
        self.dir.join("link-tables.json")
    }

    pub fn feed_sets(&self) -> Result<BTreeMap<String, FeedSet>> {
        let file = read::<FeedSetFile>(&self.feed_sets_path())?;
        Ok(match file {
            Some(file) => {
                check_version(file.schema_version)?;
                file.feed_sets
            }
            None => BTreeMap::new(),
        })
    }

    /// The feeds of a set, for [`crate::FeedSelection::resolve`].
    pub fn feeds_of_set(&self, id: &str) -> Result<Option<Vec<String>>> {
        Ok(self.feed_sets()?.remove(id).map(|set| set.feed_ids))
    }

    /// Adds or replaces a feed set.
    pub fn put_feed_set(&self, id: &str, set: FeedSet) -> Result<()> {
        ensure!(
            !id.is_empty()
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
            "'{id}' is not an id; use letters, digits, '-', '_' and '.'"
        );
        check_feed_ids(&set.feed_ids)?;
        let mut feed_sets = self.feed_sets()?;
        feed_sets.insert(id.to_owned(), set);
        self.write_feed_sets(feed_sets)
    }

    /// Whether there was one.
    pub fn remove_feed_set(&self, id: &str) -> Result<bool> {
        let mut feed_sets = self.feed_sets()?;
        let removed = feed_sets.remove(id).is_some();
        if removed {
            self.write_feed_sets(feed_sets)?;
        }
        Ok(removed)
    }

    fn write_feed_sets(&self, feed_sets: BTreeMap<String, FeedSet>) -> Result<()> {
        let file = FeedSetFile {
            schema_version: SCHEMA_VERSION,
            feed_sets,
        };
        write(&self.feed_sets_path(), &file, false)
    }

    pub fn realtime_sources(&self) -> Result<RealtimeSources> {
        let path = self.realtime_sources_path();
        let sources = read::<RealtimeSources>(&path)?.unwrap_or_default();
        sources
            .validate()
            .with_context(|| format!("in {}", path.display()))?;
        Ok(sources)
    }

    /// Other users of the machine cannot read the file, as it can hold keys.
    pub fn write_realtime_sources(&self, sources: &RealtimeSources) -> Result<()> {
        sources.validate()?;
        write(&self.realtime_sources_path(), sources, true)
    }

    pub fn corrections(&self) -> Result<LinkCorrections> {
        let path = self.corrections_path();
        if path.exists() {
            LinkCorrections::load(&path)
        } else {
            Ok(LinkCorrections::default())
        }
    }

    pub fn write_corrections(&self, corrections: &LinkCorrections) -> Result<()> {
        corrections.validate()?;
        write(&self.corrections_path(), corrections, false)
    }

    pub fn link_tables(&self) -> Result<Vec<LinkTableEntry>> {
        let file = read::<LinkTableFile>(&self.link_tables_path())?;
        Ok(match file {
            Some(file) => {
                check_version(file.schema_version)?;
                file.tables
            }
            None => Vec::new(),
        })
    }

    /// Writes a table and registers it in place of an earlier one for the
    /// same feeds, dataset and profile. The other tables are not touched.
    pub fn put_link_table(&self, mut entry: LinkTableEntry, table: &PairTable) -> Result<()> {
        entry.file = format!(
            "links-{}-{}-{}-{}.bin",
            entry.dataset_id, entry.profile_id, entry.feeds[0].feed_id, entry.feeds[1].feed_id
        )
        .replace(['/', '\\'], "_");
        write_packed_transit_transfer_table(self.dir.join(&entry.file), table.table())?;
        let mut tables = self.link_tables()?;
        tables.retain(|known| !known.is_for(&entry));
        tables.push(entry);
        self.write_link_tables(tables)
    }

    fn write_link_tables(&self, tables: Vec<LinkTableEntry>) -> Result<()> {
        let file = LinkTableFile {
            schema_version: SCHEMA_VERSION,
            tables,
        };
        write(&self.link_tables_path(), &file, false)
    }

    pub fn read_link_table(&self, entry: &LinkTableEntry) -> Result<Arc<PairTable>> {
        let path = self.dir.join(&entry.file);
        let table = read_packed_transit_transfer_table(&path)
            .with_context(|| format!("reading link table {}", path.display()))?;
        Ok(Arc::new(PairTable::from_table(table)?))
    }

    /// Removes the link tables and realtime sources of a deleted feed. Feed
    /// sets keep its id, so that they work again after a new import.
    pub fn remove_feed(&self, feed_id: &str) -> Result<()> {
        let tables = self.link_tables()?;
        let (gone, kept): (Vec<_>, Vec<_>) = tables
            .into_iter()
            .partition(|table| table.feeds.iter().any(|feed| feed.feed_id == feed_id));
        if !gone.is_empty() {
            self.write_link_tables(kept)?;
            for table in gone {
                let _ = fs::remove_file(self.dir.join(table.file));
            }
        }
        let mut sources = self.realtime_sources()?;
        if sources.feeds.remove(feed_id).is_some() {
            self.write_realtime_sources(&sources)?;
        }
        Ok(())
    }
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    serde_json::from_str(&raw)
        .map(Some)
        .with_context(|| format!("parsing {}", path.display()))
}

/// Writes beside the file and renames, so that a reader sees a whole file.
fn write(path: &Path, value: &impl Serialize, private: bool) -> Result<()> {
    let dir = path.parent().context("the path has no directory")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let part = path.with_extension("part");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    let file = options
        .open(&part)
        .with_context(|| format!("writing {}", part.display()))?;
    serde_json::to_writer_pretty(&file, value)?;
    fs::rename(&part, path).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_store_keeps_sets_and_sources() {
        let dir = std::env::temp_dir().join(format!("netweevil-network-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = NetworkStore::new(&dir);
        assert!(store.feed_sets().unwrap().is_empty());
        assert!(store.corrections().unwrap().links.is_empty());
        let set = FeedSet {
            label: "South".into(),
            feed_ids: vec!["a".into(), "b".into()],
        };
        store.put_feed_set("south", set).unwrap();
        assert_eq!(store.feeds_of_set("south").unwrap().unwrap(), ["a", "b"]);
        assert!(store.put_feed_set("../x", FeedSet::default()).is_err());
        assert!(store.put_feed_set("empty", FeedSet::default()).is_err());
        assert!(store.remove_feed_set("south").unwrap());
        assert!(!store.remove_feed_set("south").unwrap());

        let mut sources = RealtimeSources::default();
        let address = RealtimeSourceConfig::new("https://example.test/tu.pb");
        sources.feeds.insert("a".into(), vec![address]);
        store.write_realtime_sources(&sources).unwrap();
        assert_eq!(store.realtime_sources().unwrap(), sources);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = store.realtime_sources_path();
            assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o77, 0);
        }
        store.remove_feed("a").unwrap();
        assert!(store.realtime_sources().unwrap().feeds.is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }
}
