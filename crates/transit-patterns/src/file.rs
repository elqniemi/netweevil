//! The pattern timetable file: a header and raw arrays that are used in place.
//!
//! ```text
//! magic (8 bytes) | header length (u64) | array count (u64)
//! | array count x (file offset u64, byte length u64) | header (bincode)
//! | arrays, little-endian, each at a 64-byte aligned offset
//! ```
//!
//! The order of the arrays is fixed by [`PatternTimetable::sections`]. Natively
//! the file is memory-mapped and every array borrows the map. On wasm the
//! file is read once into memory and the arrays borrow that buffer.

#[cfg(target_endian = "big")]
compile_error!("the pattern timetable stores raw little-endian arrays");

use std::any::Any;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use bytemuck::Pod;
use netweevil_core::Column;

use super::PatternTimetable;

pub(super) const MAGIC: &[u8; 8] = b"NWTRPT01";
const ALIGNMENT: u64 = 64;

/// Strings in one byte pool.
#[derive(Debug, Clone, Default)]
pub(crate) struct Strings {
    /// Pool end of each string.
    pub(super) ends: Column<u32>,
    pub(super) bytes: Column<u8>,
}

impl Strings {
    pub(super) fn from_parts(ends: Vec<u64>, bytes: Vec<u8>) -> Result<Self> {
        ensure!(
            u32::try_from(bytes.len()).is_ok(),
            "the GTFS feed has more than 4 GiB of ids or names"
        );
        Ok(Self {
            ends: ends
                .into_iter()
                .map(|end| end as u32)
                .collect::<Vec<_>>()
                .into(),
            bytes: bytes.into(),
        })
    }

    pub(super) fn collect<'a>(values: impl IntoIterator<Item = &'a str>) -> Result<Self> {
        let mut ends = Vec::new();
        let mut bytes = Vec::new();
        for value in values {
            bytes.extend_from_slice(value.as_bytes());
            ends.push(bytes.len() as u64);
        }
        Self::from_parts(ends, bytes)
    }

    pub(crate) fn len(&self) -> usize {
        self.ends.len()
    }

    pub(crate) fn get(&self, index: u32) -> &str {
        let index = index as usize;
        let start = index.checked_sub(1).map_or(0, |last| self.ends[last]);
        std::str::from_utf8(&self.bytes[start as usize..self.ends[index] as usize])
            .unwrap_or("\u{fffd}")
    }
}

/// Visits every array of a timetable in file order: to write them, or to fill
/// them from a file.
pub(super) trait Sections {
    fn section<T: Pod + Send + Sync>(&mut self, column: &mut Column<T>) -> Result<()>;

    fn strings(&mut self, strings: &mut Strings) -> Result<()> {
        self.section(&mut strings.ends)?;
        self.section(&mut strings.bytes)
    }
}

/// Keeps a (cheap) handle of every array for writing.
#[derive(Default)]
struct Collect {
    sections: Vec<Box<dyn RawBytes>>,
}

trait RawBytes {
    fn raw(&self) -> &[u8];
}

impl<T: Pod> RawBytes for Column<T> {
    fn raw(&self) -> &[u8] {
        bytemuck::cast_slice(self)
    }
}

impl Sections for Collect {
    fn section<T: Pod + Send + Sync>(&mut self, column: &mut Column<T>) -> Result<()> {
        // Taken, not cloned: cloning an owned column would copy it.
        self.sections.push(Box::new(std::mem::take(column)));
        Ok(())
    }
}

/// Hands out the arrays of a file buffer.
struct Borrow {
    owner: Arc<FileBytes>,
    /// Remaining `(offset, length)` entries, last first.
    entries: Vec<(u64, u64)>,
}

impl Sections for Borrow {
    fn section<T: Pod + Send + Sync>(&mut self, column: &mut Column<T>) -> Result<()> {
        let (offset, length) = self
            .entries
            .pop()
            .context("pattern timetable is missing an array")?;
        let bytes = usize::try_from(offset)
            .ok()
            .zip(usize::try_from(length).ok())
            .and_then(|(offset, length)| self.owner.bytes().get(offset..)?.get(..length))
            .context("pattern timetable is truncated")?;
        let owner: Arc<dyn Any + Send + Sync> = self.owner.clone();
        // SAFETY: `bytes` lies in the buffer that `owner` holds: a read-only
        // map of a file that writers replace by rename and never modify in
        // place, or a buffer that nothing mutates.
        *column = unsafe { Column::from_shared(owner, bytes) }
            .context("pattern timetable has a misaligned array")?;
        Ok(())
    }
}

impl PatternTimetable {
    /// Writes the file through a temporary sibling that is renamed into
    /// place, so a process that has the old file mapped keeps reading it.
    pub fn write(mut self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let header = bincode::serialize(&self.header).context("encoding the timetable header")?;
        let mut collect = Collect::default();
        self.sections(&mut collect)?;
        let sections = collect.sections;

        let mut offset = (8 + 8 + 8 + 16 * sections.len() + header.len()) as u64;
        let mut entries = Vec::with_capacity(sections.len());
        for section in &sections {
            offset = offset.next_multiple_of(ALIGNMENT);
            entries.push((offset, section.raw().len() as u64));
            offset += section.raw().len() as u64;
        }

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating directory {}", parent.display()))?;
        }
        let temporary = temporary_sibling(path, "partial");
        let write = || -> std::io::Result<()> {
            let mut writer = BufWriter::with_capacity(1 << 20, File::create(&temporary)?);
            writer.write_all(MAGIC)?;
            writer.write_all(&(header.len() as u64).to_le_bytes())?;
            writer.write_all(&(sections.len() as u64).to_le_bytes())?;
            for (offset, length) in &entries {
                writer.write_all(&offset.to_le_bytes())?;
                writer.write_all(&length.to_le_bytes())?;
            }
            writer.write_all(&header)?;
            let mut position = (24 + 16 * sections.len() + header.len()) as u64;
            for (section, (offset, length)) in sections.iter().zip(&entries) {
                writer.write_all(&[0; ALIGNMENT as usize][..(offset - position) as usize])?;
                writer.write_all(section.raw())?;
                position = offset + length;
            }
            writer.flush()?;
            drop(writer);
            fs::rename(&temporary, path)
        };
        write()
            .inspect_err(|_| {
                let _ = fs::remove_file(&temporary);
            })
            .with_context(|| format!("writing pattern timetable {}", path.display()))
    }

    /// Opens a timetable file. Natively this maps the file and reads only its
    /// header; the arrays are paged in as queries touch them.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let parse = || -> Result<Self> {
            let owner = Arc::new(read_file(path)?);
            let bytes = owner.bytes();
            let Some(rest) = bytes.strip_prefix(MAGIC.as_slice()) else {
                bail!("not a supported pattern timetable; re-import the GTFS feed");
            };
            let word = |index: usize| -> Result<u64> {
                let bytes = rest.get(index * 8..index * 8 + 8).context("truncated")?;
                Ok(u64::from_le_bytes(bytes.try_into().expect("eight bytes")))
            };
            let header_length = usize::try_from(word(0)?)?;
            let count = usize::try_from(word(1)?)?;
            ensure!(count < 1024, "invalid array count");
            let mut entries = (0..count)
                .map(|entry| Ok((word(2 + entry * 2)?, word(3 + entry * 2)?)))
                .collect::<Result<Vec<_>>>()?;
            entries.reverse();
            let header = rest
                .get(16 + count * 16..)
                .and_then(|rest| rest.get(..header_length))
                .context("truncated header")?;
            let mut timetable = Self {
                header: bincode::deserialize(header).context("decoding the header")?,
                ..Self::default()
            };
            let mut borrow = Borrow {
                owner: Arc::clone(&owner),
                entries,
            };
            timetable.sections(&mut borrow)?;
            ensure!(borrow.entries.is_empty(), "unexpected extra arrays");
            timetable.check()?;
            Ok(timetable)
        };
        parse().with_context(|| format!("reading pattern timetable {}", path.display()))
    }
}

/// A file name next to `path` for this process.
pub(super) fn temporary_sibling(path: &Path, label: &str) -> PathBuf {
    // WASI has no process ids, and one instance writes at a time.
    #[cfg(target_family = "wasm")]
    let process_id = 0_u32;
    #[cfg(not(target_family = "wasm"))]
    let process_id = std::process::id();
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{label}-{process_id}"));
    PathBuf::from(name)
}

#[cfg(not(target_family = "wasm"))]
struct FileBytes(memmap2::Mmap);

#[cfg(not(target_family = "wasm"))]
impl FileBytes {
    fn bytes(&self) -> &[u8] {
        &self.0
    }
}

#[cfg(not(target_family = "wasm"))]
fn read_file(path: &Path) -> Result<FileBytes> {
    let file = File::open(path)?;
    let mut magic = [0_u8; 8];
    (&file)
        .read_exact(&mut magic)
        .context("the file is too short")?;
    // SAFETY: `PatternTimetable::write` replaces files by renaming a complete
    // temporary file into place and never writes to a published file, so the
    // mapped bytes do not change while mapped.
    let map = unsafe { memmap2::Mmap::map(&file) }.context("memory-mapping the file")?;
    Ok(FileBytes(map))
}

/// The file in eight-byte words, so that the arrays are aligned for every
/// element type.
#[cfg(target_family = "wasm")]
struct FileBytes {
    words: Vec<u64>,
    length: usize,
}

#[cfg(target_family = "wasm")]
impl FileBytes {
    fn bytes(&self) -> &[u8] {
        &bytemuck::cast_slice(&self.words)[..self.length]
    }
}

#[cfg(target_family = "wasm")]
fn read_file(path: &Path) -> Result<FileBytes> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut words = Vec::<u64>::new();
    let length = usize::try_from(size)
        .ok()
        .filter(|length| words.try_reserve_exact(length.div_ceil(8)).is_ok())
        .with_context(|| format!("not enough memory to load {} MB", size >> 20))?;
    words.resize(length.div_ceil(8), 0);
    file.read_exact(&mut bytemuck::cast_slice_mut(&mut words)[..length])?;
    Ok(FileBytes { words, length })
}
