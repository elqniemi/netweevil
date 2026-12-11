//! Takes the feed files out of a repository archive.
//!
//! The archive of a repository also has code. Only files of the `feeds`
//! directory with the wanted ending are read; the bytes of every other entry
//! are passed over.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use flate2::read::GzDecoder;

const BLOCK: usize = 512;
/// A feed file larger than this is not a feed file.
const MAX_FILE_BYTES: u64 = 32 << 20;
const MAX_FILES: usize = 20_000;

/// Files of the `feeds` directory, and the commit and date of the archive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceArchive {
    pub files: BTreeMap<String, String>,
    /// `git archive` writes the commit id into the archive.
    pub commit: Option<String>,
    /// Newest file time as `YYYY-MM-DD`, which is the date of the commit.
    pub date: Option<String>,
}

fn octal(field: &[u8]) -> Result<u64> {
    let text = std::str::from_utf8(field)?
        .trim_matches(|c: char| c == '\0' || c == ' ')
        .to_string();
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(&text, 8).context("a number of the archive is not octal")
}

fn text_field(field: &[u8]) -> String {
    let end = field
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

/// `length key=value\n` records of an extended header.
fn extended_value(records: &[u8], key: &str) -> Option<String> {
    let mut rest = records;
    while let Some(space) = rest.iter().position(|byte| *byte == b' ') {
        let length = std::str::from_utf8(&rest[..space])
            .ok()?
            .parse::<usize>()
            .ok()?;
        if length <= space || length > rest.len() {
            return None;
        }
        let record = std::str::from_utf8(&rest[space + 1..length]).ok()?;
        if let Some((name, value)) = record.trim_end_matches('\n').split_once('=')
            && name == key
        {
            return Some(value.to_string());
        }
        rest = &rest[length..];
    }
    None
}

/// Reads `*/feeds/*<suffix>` of a `.tar.gz` file.
pub fn read_feed_files(archive: impl Read, suffix: &str) -> Result<SourceArchive> {
    let mut tar = GzDecoder::new(archive);
    let mut result = SourceArchive::default();
    let mut newest = 0_u64;
    let mut long_name = None::<String>;
    let mut header = [0_u8; BLOCK];
    loop {
        match tar.read_exact(&mut header) {
            Ok(()) => {}
            Err(error)
                if error.kind() == io::ErrorKind::UnexpectedEof && !result.files.is_empty() =>
            {
                bail!("the archive is not complete")
            }
            Err(error) => return Err(error).context("reading the archive"),
        }
        if header.iter().all(|byte| *byte == 0) {
            break;
        }
        ensure!(
            &header[257..262] == b"ustar",
            "the archive is not a tar file"
        );
        let size = octal(&header[124..136])?;
        let padded = size.div_ceil(BLOCK as u64) * BLOCK as u64;
        let kind = header[156];
        let mut name = text_field(&header[..100]);
        let prefix = text_field(&header[345..500]);
        if !prefix.is_empty() {
            name = format!("{prefix}/{name}");
        }
        if matches!(kind, b'g' | b'x' | b'L') {
            ensure!(
                size <= 1 << 20,
                "an extended header of the archive is too large"
            );
            let mut records = vec![0_u8; padded as usize];
            tar.read_exact(&mut records)?;
            records.truncate(size as usize);
            match kind {
                b'g' => result.commit = extended_value(&records, "comment").or(result.commit),
                b'x' => long_name = extended_value(&records, "path"),
                _ => long_name = Some(text_field(&records)),
            }
            continue;
        }
        let name = long_name.take().unwrap_or(name);
        newest = newest.max(octal(&header[136..148])?);
        let wanted = matches!(kind, b'0' | 0)
            .then(|| feed_file_name(&name, suffix))
            .flatten();
        match wanted {
            Some(file) => {
                ensure!(size <= MAX_FILE_BYTES, "{file} is too large");
                ensure!(
                    result.files.len() < MAX_FILES,
                    "the archive has too many feed files"
                );
                let mut bytes = vec![0_u8; padded as usize];
                tar.read_exact(&mut bytes)?;
                bytes.truncate(size as usize);
                let text =
                    String::from_utf8(bytes).with_context(|| format!("{file} is not UTF-8"))?;
                result.files.insert(file, text);
            }
            None => {
                let skipped = io::copy(&mut tar.by_ref().take(padded), &mut io::sink())?;
                ensure!(skipped == padded, "the archive is not complete");
            }
        }
    }
    ensure!(
        !result.files.is_empty(),
        "the archive has no feeds/*{suffix} file"
    );
    result.date = (newest > 0).then(|| civil_date(newest / 86_400));
    Ok(result)
}

/// The file name of `<root>/feeds/<file><suffix>`, without a directory.
fn feed_file_name(path: &str, suffix: &str) -> Option<String> {
    let mut parts = path.trim_start_matches("./").split('/');
    let (_root, directory, file) = (parts.next()?, parts.next()?, parts.next()?);
    (directory == "feeds" && parts.next().is_none() && file.ends_with(suffix))
        .then(|| file.to_string())
}

/// Reads the same files from a directory, such as a checkout.
pub fn read_feed_files_dir(directory: &Path, suffix: &str) -> Result<BTreeMap<String, String>> {
    let feeds = directory.join("feeds");
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(&feeds).with_context(|| format!("reading {}", feeds.display()))? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.ends_with(suffix) {
            let text =
                fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            files.insert(name.to_string(), text);
        }
    }
    ensure!(
        !files.is_empty(),
        "{} has no *{suffix} file",
        feeds.display()
    );
    Ok(files)
}

/// Days since 1970 as a calendar date.
fn civil_date(days: u64) -> String {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}
