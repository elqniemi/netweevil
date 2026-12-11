//! Reads the tables of a GTFS feed, one at a time and as streams.
//!
//! A national `stop_times.txt` is more than a gigabyte of text, so no reader
//! here returns a large table as one string. The same type serves a zip
//! archive, a directory and the tables an editor or a filter holds in memory.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, Cursor, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use csv::StringRecord;
use zip::ZipArchive;

const UTF8_BOM: &[u8; 3] = b"\xef\xbb\xbf";

/// The tables that the importer reads.
const IMPORTED_TABLES: [&str; 19] = [
    "agency.txt",
    "stops.txt",
    "routes.txt",
    "trips.txt",
    "stop_times.txt",
    "frequencies.txt",
    "transfers.txt",
    "shapes.txt",
    "calendar.txt",
    "calendar_dates.txt",
    "fare_attributes.txt",
    "fare_rules.txt",
    "fare_products.txt",
    "fare_leg_rules.txt",
    "fare_transfer_rules.txt",
    "stop_areas.txt",
    "route_networks.txt",
    "timeframes.txt",
    "rider_categories.txt",
];

/// Tables held in memory, for feeds that a filter or an editor builds.
#[derive(Default)]
pub(crate) struct GtfsFiles {
    inner: HashMap<&'static str, String>,
}

impl GtfsFiles {
    pub(crate) fn names() -> [&'static str; 19] {
        IMPORTED_TABLES
    }

    pub(crate) fn insert(&mut self, name: &'static str, text: String) {
        self.inner.insert(name, text);
    }

    #[cfg(test)]
    pub(crate) fn get(&self, name: &'static str) -> Option<&str> {
        self.inner.get(name).map(String::as_str)
    }
}

/// Where the tables of a feed come from.
pub(crate) enum GtfsFeed {
    Dir(PathBuf),
    Zip(Box<ZipArchive<BufReader<File>>>),
    Memory(GtfsFiles),
}

impl GtfsFeed {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        if path.is_dir() {
            return Ok(Self::Dir(path.to_path_buf()));
        }
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let archive = ZipArchive::new(BufReader::new(file)).context("opening GTFS zip")?;
        Ok(Self::Zip(Box::new(archive)))
    }

    /// The files of the feed, in the order of the source.
    pub(crate) fn names(&self) -> Result<Vec<String>> {
        match self {
            Self::Dir(dir) => {
                let mut names = Vec::new();
                for entry in fs::read_dir(dir)? {
                    let entry = entry?;
                    if entry.file_type()?.is_file()
                        && let Some(name) = entry.file_name().to_str()
                    {
                        names.push(name.to_string());
                    }
                }
                names.sort();
                Ok(names)
            }
            Self::Zip(archive) => Ok(archive
                .file_names()
                .filter(|name| !name.ends_with('/'))
                .map(str::to_string)
                .collect()),
            Self::Memory(files) => {
                let mut names = files
                    .inner
                    .keys()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>();
                names.sort();
                Ok(names)
            }
        }
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        match self {
            Self::Dir(dir) => dir.join(name).is_file(),
            Self::Zip(archive) => archive.index_for_name(name).is_some(),
            Self::Memory(files) => files.inner.contains_key(name),
        }
    }

    pub(crate) fn require(&self, name: &str) -> Result<()> {
        if self.has(name) {
            Ok(())
        } else {
            bail!("GTFS feed is missing required {name}")
        }
    }

    /// Size of the file in bytes, uncompressed; 0 when unknown.
    pub(crate) fn size(&mut self, name: &str) -> u64 {
        match self {
            Self::Dir(dir) => fs::metadata(dir.join(name)).map_or(0, |meta| meta.len()),
            Self::Zip(archive) => archive.by_name(name).map_or(0, |file| file.size()),
            Self::Memory(files) => files.inner.get(name).map_or(0, |text| text.len() as u64),
        }
    }

    /// The bytes of a file, as the source has them.
    pub(crate) fn read(&mut self, name: &str) -> Result<Option<Box<dyn Read + '_>>> {
        match self {
            Self::Dir(dir) => {
                let path = dir.join(name);
                if !path.is_file() {
                    return Ok(None);
                }
                let file =
                    File::open(&path).with_context(|| format!("opening {}", path.display()))?;
                Ok(Some(Box::new(file)))
            }
            Self::Zip(archive) => {
                if archive.index_for_name(name).is_none() {
                    return Ok(None);
                }
                let file = archive
                    .by_name(name)
                    .with_context(|| format!("reading {name} from GTFS zip"))?;
                Ok(Some(Box::new(file)))
            }
            Self::Memory(files) => Ok(files
                .inner
                .get(name)
                .map(|text| Box::new(Cursor::new(text.as_bytes())) as Box<dyn Read>)),
        }
    }

    /// Opens a table for reading row by row.
    pub(crate) fn table(&mut self, name: &'static str) -> Result<Option<GtfsTable<'_>>> {
        let Some(read) = self.read(name)? else {
            return Ok(None);
        };
        let read = without_bom(read).with_context(|| format!("reading {name}"))?;
        let mut reader = csv::ReaderBuilder::new()
            .buffer_capacity(1 << 18)
            .from_reader(read);
        let headers = reader
            .headers()
            .with_context(|| format!("reading the header of {name}"))?
            .clone();
        Ok(Some(GtfsTable {
            reader,
            headers,
            name,
        }))
    }

    /// A table that the feed must have.
    pub(crate) fn required_table(&mut self, name: &'static str) -> Result<GtfsTable<'_>> {
        self.table(name)?
            .ok_or_else(|| anyhow!("GTFS feed is missing required {name}"))
    }

    /// A whole table as text, for the small optional ones.
    pub(crate) fn text(&mut self, name: &str) -> Result<Option<String>> {
        let Some(read) = self.read(name)? else {
            return Ok(None);
        };
        let mut text = String::new();
        without_bom(read)
            .and_then(|mut read| read.read_to_string(&mut text))
            .with_context(|| format!("reading {name}"))?;
        Ok(Some(text))
    }
}

/// UTF-8 byte order marks are common in feeds exported by spreadsheet and
/// database tooling. Only leading marks go; an embedded U+FEFF is data.
fn without_bom<'a>(mut read: Box<dyn Read + 'a>) -> std::io::Result<Box<dyn Read + 'a>> {
    loop {
        let mut head = Vec::with_capacity(UTF8_BOM.len());
        read.by_ref()
            .take(UTF8_BOM.len() as u64)
            .read_to_end(&mut head)?;
        if head != UTF8_BOM {
            return Ok(Box::new(Cursor::new(head).chain(read)));
        }
    }
}

/// One table, read as a stream.
pub(crate) struct GtfsTable<'a> {
    reader: csv::Reader<Box<dyn Read + 'a>>,
    pub(crate) headers: StringRecord,
    name: &'static str,
}

impl GtfsTable<'_> {
    pub(crate) fn column(&self, name: &str) -> Option<usize> {
        self.headers.iter().position(|candidate| candidate == name)
    }

    pub(crate) fn required_column(&self, name: &str) -> Result<usize> {
        self.column(name)
            .ok_or_else(|| anyhow!("missing required GTFS column '{name}'"))
    }

    /// Reads the next row into `record`; false at the end of the table.
    pub(crate) fn next(&mut self, record: &mut StringRecord) -> Result<bool> {
        self.reader
            .read_record(record)
            .with_context(|| format!("reading {}", self.name))
    }
}
