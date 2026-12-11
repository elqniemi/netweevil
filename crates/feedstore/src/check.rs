//! Checks a downloaded file before anything uses it.
//!
//! No entry of an archive is ever written under its own name, so a path in
//! an archive cannot lead anywhere. An archive with such a name is refused
//! all the same.

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use flate2::read::GzDecoder;
use zip::ZipArchive;

#[derive(Debug, Clone, Copy)]
pub struct ZipLimits {
    /// Longest download.
    pub download_bytes: u64,
    pub entries: usize,
    /// All entries together after expansion.
    pub expanded_bytes: u64,
    /// Expanded size over compressed size, for entries above `free_bytes`.
    pub ratio: u64,
    pub free_bytes: u64,
}

impl Default for ZipLimits {
    fn default() -> Self {
        Self {
            download_bytes: 8 << 30,
            entries: 10_000,
            expanded_bytes: 64 << 30,
            ratio: 200,
            free_bytes: 64 << 20,
        }
    }
}

const REQUIRED: [&str; 5] = [
    "agency.txt",
    "stops.txt",
    "routes.txt",
    "trips.txt",
    "stop_times.txt",
];

type Archive = ZipArchive<BufReader<File>>;

fn open(path: &Path) -> Result<Archive> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut start = Vec::new();
    (&mut file).take(512).read_to_end(&mut start)?;
    if !start.starts_with(b"PK") {
        let first = start
            .strip_prefix(b"\xef\xbb\xbf")
            .unwrap_or(&start)
            .trim_ascii_start()
            .first();
        bail!(match first {
            None => "the server sent an empty file",
            Some(b'<') => "the server sent a web page (HTML or XML) and not a GTFS zip",
            Some(b'{' | b'[') => "the server sent JSON and not a GTFS zip",
            Some(_) => "the server sent a file that is not a zip archive",
        });
    }
    ZipArchive::new(BufReader::new(
        File::open(path).with_context(|| format!("opening {}", path.display()))?,
    ))
    .context("the file is a damaged zip archive")
}

fn check_name(name: &str) -> Result<()> {
    let bad = name.is_empty()
        || name.starts_with('/')
        || name.contains(['\\', '\0'])
        || name.as_bytes().get(1) == Some(&b':')
        || name.split('/').any(|part| part == "..");
    ensure!(
        !bad,
        "the zip archive has an entry with an unsafe path: {name:?}"
    );
    Ok(())
}

/// Checks names, sizes and contents, and returns the directory of the feed
/// tables in the archive: `""` for the root, or `feed/`.
pub fn check_gtfs_zip(path: &Path, limits: &ZipLimits) -> Result<String> {
    let mut archive = open(path)?;
    check_entries(&mut archive, limits)?;
    let names = archive
        .file_names()
        .filter(|name| !name.starts_with("__MACOSX/"))
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut roots = names
        .iter()
        .filter_map(|name| name.strip_suffix("stops.txt"))
        .filter(|root| root.is_empty() || root.ends_with('/'))
        .collect::<Vec<_>>();
    roots.sort_unstable();
    let root = match roots.as_slice() {
        ["", ..] => "",
        [root] => root,
        [] => bail!("the zip archive is not a GTFS feed: it has no stops.txt"),
        _ => bail!(
            "the zip archive has more than one GTFS feed, in {}",
            roots.join(", ")
        ),
    };
    let has = |file: &str| names.iter().any(|name| *name == format!("{root}{file}"));
    let missing = REQUIRED
        .into_iter()
        .filter(|file| !has(file))
        .collect::<Vec<_>>();
    ensure!(
        missing.is_empty(),
        "the GTFS feed is not complete: {} is missing",
        missing.join(", ")
    );
    ensure!(
        has("calendar.txt") || has("calendar_dates.txt"),
        "the GTFS feed is not complete: it has no calendar.txt and no calendar_dates.txt"
    );
    let root = root.to_string();
    read_entries(&mut archive)?;
    Ok(root)
}

fn check_entries(archive: &mut Archive, limits: &ZipLimits) -> Result<()> {
    ensure!(
        archive.len() <= limits.entries,
        "the zip archive has {} entries; the limit is {}",
        archive.len(),
        limits.entries
    );
    let mut total = 0_u64;
    for index in 0..archive.len() {
        let entry = archive
            .by_index_raw(index)
            .context("the file is a damaged zip archive")?;
        check_name(entry.name())?;
        ensure!(
            !entry.encrypted(),
            "the zip archive needs a password ({})",
            entry.name()
        );
        total = total.saturating_add(entry.size());
        ensure!(
            entry.size() <= limits.free_bytes
                || entry.size() / entry.compressed_size().max(1) <= limits.ratio,
            "{} of the zip archive expands {} times; the limit is {}",
            entry.name(),
            entry.size() / entry.compressed_size().max(1),
            limits.ratio
        );
    }
    ensure!(
        total <= limits.expanded_bytes,
        "the zip archive expands to {total} bytes; the limit is {}",
        limits.expanded_bytes
    );
    Ok(())
}

/// Expands every entry into nothing. That finds a truncated archive, a wrong
/// checksum, and an entry that is longer than the archive says.
fn read_entries(archive: &mut Archive) -> Result<()> {
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .context("the file is a damaged zip archive")?;
        let (name, size) = (entry.name().to_string(), entry.size());
        // The checksum is compared at the end of the entry, so the read must
        // reach it; one byte more shows an entry that is too long.
        let read = std::io::copy(&mut entry.take(size + 1), &mut std::io::sink())
            .with_context(|| format!("{name} of the zip archive is damaged"))?;
        ensure!(
            read == size,
            "{name} of the zip archive is not as long as the archive says"
        );
    }
    Ok(())
}

/// Turns the download into a GTFS zip with its tables at the root. `work` is
/// a free file name next to it. The result is at `path`.
pub(crate) fn prepare(
    path: &Path,
    work: &Path,
    inner_file: Option<&str>,
    limits: &ZipLimits,
) -> Result<Option<String>> {
    let mut note = None;
    let mut magic = [0_u8; 2];
    let is_gzip = File::open(path)?.read_exact(&mut magic).is_ok() && magic == [0x1f, 0x8b];
    if is_gzip {
        // Compressed on the way, or a .gz file.
        let packed = fs::metadata(path)?.len();
        let limit = limits
            .free_bytes
            .max(packed.saturating_mul(limits.ratio))
            .min(limits.download_bytes);
        let reader = GzDecoder::new(BufReader::new(File::open(path)?));
        copy_limited(reader, work, limit).context("expanding the gzip download")?;
        fs::rename(work, path)?;
    }
    if let Some(inner) = inner_file {
        let mut archive = open(path)?;
        check_entries(&mut archive, limits)?;
        let entry = archive
            .by_name(inner)
            .with_context(|| format!("the zip archive has no file {inner}"))?;
        copy_limited(entry, work, limits.download_bytes)
            .with_context(|| format!("reading {inner}"))?;
        drop(archive);
        fs::rename(work, path)?;
        note = Some(format!("the feed is the file {inner} of the download"));
    }
    let root = check_gtfs_zip(path, limits)?;
    if !root.is_empty() {
        move_to_root(path, work, &root)?;
        fs::rename(work, path)?;
        note = Some(format!(
            "the tables were moved from the directory {root} of the archive to its root"
        ));
    }
    Ok(note)
}

fn copy_limited(reader: impl Read, target: &Path, limit: u64) -> Result<()> {
    let mut file =
        File::create(target).with_context(|| format!("creating {}", target.display()))?;
    let written = std::io::copy(&mut reader.take(limit + 1), &mut file)?;
    ensure!(written <= limit, "it expands to more than {limit} bytes");
    Ok(())
}

/// Copies the compressed entries of one directory without expanding them.
fn move_to_root(path: &Path, target: &Path, root: &str) -> Result<()> {
    let mut archive = open(path)?;
    let file = File::create(target).with_context(|| format!("creating {}", target.display()))?;
    let mut writer = zip::ZipWriter::new(BufWriter::new(file));
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index)?;
        let name = entry.name().to_string();
        if let Some(short) = name.strip_prefix(root)
            && !short.is_empty()
            && !short.contains('/')
        {
            writer.raw_copy_file_rename(entry, short)?;
        }
    }
    writer.finish()?.flush()?;
    Ok(())
}
