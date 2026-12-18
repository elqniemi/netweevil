//! Compact sectioned bundle format.
//!
//! Every array a query reads is a raw section: little-endian values in the
//! layout the engine uses, uncompressed and 64-byte aligned within the file,
//! so a reader hands them out as [`Column`]s borrowing the memory-mapped
//! file. Loading a bundle neither decodes nor reads them. Writers check what
//! they store; readers check the lengths and the ends of offset arrays and
//! leave the values alone, because looking at them would page in the file.
//!
//! Small and enum-heavy fields live in bincode sections, and columns that
//! queries rarely read (names, feature attributes, the source snapshot) use
//! the lossless encodings in [`crate::codec`] (constant, identity, delta and
//! varint, fixed-point coordinates, interned records).
//!
//! Layout: the 8-byte magic [`CURRENT_MAGIC`] followed by length-prefixed
//! sections (`u64` little-endian byte length + payload). The two high bits
//! of the length mark a deflated or a raw section; a raw section's payload
//! starts at the next 64-byte file offset after its length, and the bytes
//! between are zero. The section order is fixed per bundle type.

#[cfg(target_endian = "big")]
compile_error!("the sectioned bundle format stores raw little-endian arrays");

use std::any::Any;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
#[cfg(not(target_family = "wasm"))]
use netweevil_core::MappedFile;
use netweevil_core::{
    ACCELERATION_BUNDLE_SCHEMA_VERSION, COMPILED_PROFILE_BUNDLE_SCHEMA_VERSION, CacheBundleId,
    Column, CompiledAcceleration, CompiledCostComponent, CompiledEdgeMetric, CompiledProfileBundle,
    CompiledTemporalProfile, CompiledTemporalRules, CompiledTurnCostConfig,
    CompiledVehicleExclusions, CsrOffsets, DatasetAccelerationBundle,
    EDGE_NAME_BUNDLE_SCHEMA_VERSION, ELEVATION_RASTER_SCHEMA_VERSION, EdgeBasedTopology,
    EdgeGuidance, EdgeNameBundle, EdgeProfileAttributes, ElevationRasterHeader,
    FeatureAttributeColumn, FeatureAttributeColumnData, FeatureAttributeDefinition,
    FeatureAttributeTable, KeyedColumn, NO_FEATURE_ROW, NodeSpatialIndex, RoutingGraphArrays,
    TOPOLOGY_BUNDLE_SCHEMA_VERSION, TopologyBounds, TopologyBundle, TopologyEdgeLayers, TravelMode,
    VehicleRestrictionTable,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::codec;

/// The magic every bundle carries. Files that do not start with it are
/// rejected; there is no second format to fall back to.
const CURRENT_MAGIC: &[u8; 8] = b"NWSECB09";
const MAGIC_LEN: usize = CURRENT_MAGIC.len();

/// Error for a file that is not a current sectioned bundle.
pub(crate) fn unsupported_format_error(path: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "bundle {} uses an unsupported format; re-import the dataset and recompile profiles",
        path.display()
    )
}

/// Section length flag marking a deflate-compressed payload: a `u64`
/// little-endian inflated length followed by a raw deflate stream.
const DEFLATED: u64 = 1 << 63;
/// Section length flag marking a raw section, whose payload starts at the
/// next [`RAW_ALIGNMENT`]-byte file offset.
const RAW: u64 = 1 << 62;
/// File-offset alignment of raw section payloads: a cache line, which also
/// aligns every primitive type. Memory maps start on a page boundary, so
/// mapped payloads keep this alignment.
const RAW_ALIGNMENT: usize = 64;
const LENGTH_MASK: u64 = !(DEFLATED | RAW);
/// Sections smaller than this are never compressed.
const DEFLATE_MIN_BYTES: usize = 64 * 1024;
/// Deflated sections are split into independently compressed chunks of
/// this many inflated bytes, so one large section inflates on all cores.
/// Deflate's 32 KiB window makes the ratio loss negligible.
const DEFLATE_CHUNK_BYTES: usize = 1 << 20;

/// Compressed section layout: `u64` inflated length, `u32` chunk count,
/// one `u32` compressed length per chunk, then the raw deflate chunks.
fn deflate_chunked(section: &[u8]) -> std::io::Result<Vec<u8>> {
    let chunks = section
        .par_chunks(DEFLATE_CHUNK_BYTES)
        .map(|chunk| {
            let mut encoder = flate2::write::DeflateEncoder::new(
                Vec::with_capacity(chunk.len() / 2 + 16),
                flate2::Compression::default(),
            );
            encoder.write_all(chunk)?;
            encoder.finish()
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut out =
        Vec::with_capacity(12 + 4 * chunks.len() + chunks.iter().map(Vec::len).sum::<usize>());
    out.extend_from_slice(&(section.len() as u64).to_le_bytes());
    out.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
    for chunk in &chunks {
        out.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
    }
    for chunk in &chunks {
        out.extend_from_slice(chunk);
    }
    Ok(out)
}

fn inflate_chunked(payload: &[u8]) -> Result<Vec<u8>> {
    let mut cursor = payload;
    let mut take = |len: usize| -> Result<&[u8]> {
        if cursor.len() < len {
            bail!("truncated compressed bundle section");
        }
        let (head, tail) = cursor.split_at(len);
        cursor = tail;
        Ok(head)
    };
    let length = usize::try_from(u64::from_le_bytes(take(8)?.try_into().unwrap()))
        .context("compressed section too large")?;
    let chunk_count = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
    // Deflate expands at most ~1032:1, which also bounds the allocation
    // below for corrupt lengths.
    if chunk_count != length.div_ceil(DEFLATE_CHUNK_BYTES) || length / 1032 > payload.len() {
        bail!("compressed bundle section has an inconsistent chunk table");
    }
    let lengths = (0..chunk_count)
        .map(|_| Ok(u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize))
        .collect::<Result<Vec<_>>>()?;
    let chunks = lengths
        .into_iter()
        .map(&mut take)
        .collect::<Result<Vec<_>>>()?;
    let mut inflated = vec![0_u8; length];
    inflated
        .par_chunks_mut(DEFLATE_CHUNK_BYTES)
        .zip(chunks)
        .try_for_each(|(output, chunk)| -> Result<()> {
            let mut decoder = flate2::read::DeflateDecoder::new(chunk);
            decoder
                .read_exact(output)
                .context("inflating bundle section")?;
            if decoder.read(&mut [0_u8])? != 0 {
                bail!("compressed bundle chunk is longer than expected");
            }
            Ok(())
        })?;
    Ok(inflated)
}

/// Streams encoded sections to a bundle file as they are produced,
/// deflating large sections on all cores when that saves at least a tenth
/// of their size. Only the section being written is held in memory.
pub(crate) struct SectionWriter {
    sink: SectionSink,
    /// Bytes written so far, the file offset of the next byte.
    position: usize,
}

enum SectionSink {
    File(crate::AtomicFile),
    #[cfg(test)]
    Memory(Vec<u8>),
}

impl SectionSink {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match self {
            Self::File(file) => file.write_all(bytes),
            #[cfg(test)]
            Self::Memory(buffer) => buffer.write_all(bytes),
        }
    }
}

impl SectionWriter {
    /// Starts the bundle at `path`; it replaces any file there once
    /// [`Self::finish`] succeeds.
    pub(crate) fn create(path: &Path) -> Result<Self> {
        let mut writer = Self {
            sink: SectionSink::File(crate::AtomicFile::create(path)?),
            position: 0,
        };
        writer.write_magic()?;
        Ok(writer)
    }

    #[cfg(test)]
    pub(crate) fn in_memory() -> Self {
        Self {
            sink: SectionSink::Memory(CURRENT_MAGIC.to_vec()),
            position: MAGIC_LEN,
        }
    }

    fn write_magic(&mut self) -> Result<()> {
        self.write_bytes(CURRENT_MAGIC)
            .context("writing bundle magic")
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.sink.write_all(bytes)?;
        self.position += bytes.len();
        Ok(())
    }

    fn write_section(&mut self, section: Vec<u8>) -> Result<()> {
        let (header, payload) = if section.len() >= DEFLATE_MIN_BYTES {
            let compressed = deflate_chunked(&section).context("compressing bundle section")?;
            if compressed.len() * 10 <= section.len() * 9 {
                (compressed.len() as u64 | DEFLATED, compressed)
            } else {
                (section.len() as u64, section)
            }
        } else {
            (section.len() as u64, section)
        };
        self.write_bytes(&header.to_le_bytes())
            .context("writing section length")?;
        self.write_bytes(&payload).context("writing section")
    }

    /// Writes `values` as a raw section that readers map without copying
    /// (see [`SectionReader::read_raw`]).
    pub(crate) fn write_raw<T: bytemuck::Pod>(&mut self, values: &[T]) -> Result<()> {
        let bytes = bytemuck::cast_slice::<T, u8>(values);
        self.write_bytes(&(bytes.len() as u64 | RAW).to_le_bytes())
            .context("writing section length")?;
        let padding = self.position.next_multiple_of(RAW_ALIGNMENT) - self.position;
        self.write_bytes(&[0_u8; RAW_ALIGNMENT][..padding])
            .context("writing section padding")?;
        self.write_bytes(bytes).context("writing raw section")
    }

    pub(crate) fn write_bincode<T: Serialize>(&mut self, value: &T) -> Result<()> {
        let bytes = bincode::serialize(value).context("serializing bundle header section")?;
        self.write_section(bytes)
    }

    pub(crate) fn write_u32s(&mut self, values: &[u32]) -> Result<()> {
        self.write_section(codec::encode_u32s(values))
    }

    pub(crate) fn write_i64s(&mut self, values: &[i64]) -> Result<()> {
        self.write_section(codec::encode_i64s(values))
    }

    fn write_f64s(&mut self, values: &[f64]) -> Result<()> {
        self.write_section(codec::encode_f64s(values))
    }

    /// Writes `values` as a bincode table of distinct records plus a
    /// per-element index column.
    fn write_interned<T: Serialize>(&mut self, values: &[T]) -> Result<()> {
        let mut lookup: HashMap<Vec<u8>, u32> = HashMap::new();
        let mut table_bytes = Vec::new();
        let mut table_len = 0_u64;
        let mut indexes = Vec::with_capacity(values.len());
        let mut scratch = Vec::new();
        for value in values {
            scratch.clear();
            bincode::serialize_into(&mut scratch, value).context("serializing interned record")?;
            let index = match lookup.get(scratch.as_slice()) {
                Some(index) => *index,
                None => {
                    let index = u32::try_from(table_len).context("too many distinct records")?;
                    table_bytes.extend_from_slice(&scratch);
                    table_len += 1;
                    lookup.insert(scratch.clone(), index);
                    index
                }
            };
            indexes.push(index);
        }
        // A bincode `Vec<T>` is its u64 length followed by the elements.
        let mut table = Vec::with_capacity(table_bytes.len() + 8);
        table.extend_from_slice(&table_len.to_le_bytes());
        table.extend_from_slice(&table_bytes);
        self.write_section(table)?;
        self.write_u32s(&indexes)
    }

    /// Completes the bundle and moves it into place.
    pub(crate) fn finish(self) -> Result<()> {
        match self.sink {
            SectionSink::File(file) => file.commit(),
            #[cfg(test)]
            SectionSink::Memory(_) => Ok(()),
        }
    }

    #[cfg(test)]
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        match self.sink {
            SectionSink::Memory(buffer) => buffer,
            SectionSink::File(_) => panic!("file-backed section writer"),
        }
    }
}

/// The bytes of a bundle, shared so raw sections can be handed out as
/// [`Column`]s that keep them alive: a memory-mapped file, or a buffer.
pub(crate) trait SharedBytes: Any + Send + Sync {
    fn bytes(&self) -> &[u8];
}

#[cfg(not(target_family = "wasm"))]
impl SharedBytes for MappedFile {
    fn bytes(&self) -> &[u8] {
        self
    }
}

/// A buffer whose start is aligned like a memory map's is for raw sections,
/// so that they are borrowed from it and never copied.
#[cfg(any(test, target_family = "wasm"))]
pub(crate) struct AlignedBytes {
    start: std::ptr::NonNull<u8>,
    len: usize,
}

// SAFETY: the buffer is owned, and shared references only read it.
#[cfg(any(test, target_family = "wasm"))]
unsafe impl Send for AlignedBytes {}
// SAFETY: as above.
#[cfg(any(test, target_family = "wasm"))]
unsafe impl Sync for AlignedBytes {}

#[cfg(any(test, target_family = "wasm"))]
impl AlignedBytes {
    fn layout(len: usize) -> Option<std::alloc::Layout> {
        std::alloc::Layout::from_size_align(len.max(1), RAW_ALIGNMENT).ok()
    }

    /// A zeroed buffer of `len` bytes, or `None` when there is not enough
    /// memory.
    pub(crate) fn zeroed(len: usize) -> Option<Self> {
        // SAFETY: the layout's size is at least one byte.
        let start = unsafe { std::alloc::alloc_zeroed(Self::layout(len)?) };
        Some(Self {
            start: std::ptr::NonNull::new(start)?,
            len,
        })
    }
}

#[cfg(any(test, target_family = "wasm"))]
impl std::ops::Deref for AlignedBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: the buffer holds `len` initialized bytes.
        unsafe { std::slice::from_raw_parts(self.start.as_ptr(), self.len) }
    }
}

#[cfg(any(test, target_family = "wasm"))]
impl std::ops::DerefMut for AlignedBytes {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `deref`, and `self` is borrowed mutably.
        unsafe { std::slice::from_raw_parts_mut(self.start.as_ptr(), self.len) }
    }
}

#[cfg(any(test, target_family = "wasm"))]
impl Drop for AlignedBytes {
    fn drop(&mut self) {
        let layout = Self::layout(self.len).expect("layout of an existing buffer");
        // SAFETY: `start` was allocated with this layout.
        unsafe { std::alloc::dealloc(self.start.as_ptr(), layout) }
    }
}

#[cfg(any(test, target_family = "wasm"))]
impl SharedBytes for AlignedBytes {
    fn bytes(&self) -> &[u8] {
        self
    }
}

pub(crate) type BundleBytes = Arc<dyn SharedBytes>;

/// One framed section.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SectionKind {
    Plain,
    Deflated,
    Raw,
}

enum Section<'a> {
    Bytes(Cow<'a, [u8]>),
    Raw(&'a [u8]),
}

/// Reads sections in order. Deflated sections are all inflated up front,
/// in parallel, and each buffer is released once its section is consumed.
/// Raw sections borrow the bundle bytes.
pub(crate) struct SectionReader<'a> {
    sections: std::vec::IntoIter<Section<'a>>,
    /// Owner of the bytes, which raw sections keep alive; without one they
    /// are copied.
    owner: Option<BundleBytes>,
}

/// Splits a bundle into sections without inflating them.
fn frame_sections<'a>(bytes: &'a [u8], path: &Path) -> Result<Vec<(SectionKind, &'a [u8])>> {
    if bytes.len() < MAGIC_LEN || &bytes[..MAGIC_LEN] != CURRENT_MAGIC {
        return Err(unsupported_format_error(path));
    }
    let mut framed = Vec::new();
    let mut offset = MAGIC_LEN;
    while offset < bytes.len() {
        let header_end = offset + 8;
        if header_end > bytes.len() {
            bail!("truncated bundle: missing section length");
        }
        let header = u64::from_le_bytes(bytes[offset..header_end].try_into().unwrap());
        let kind = match (header & DEFLATED != 0, header & RAW != 0) {
            (false, false) => SectionKind::Plain,
            (true, false) => SectionKind::Deflated,
            (false, true) => SectionKind::Raw,
            (true, true) => bail!("bundle section is marked both deflated and raw"),
        };
        let start = if kind == SectionKind::Raw {
            header_end.next_multiple_of(RAW_ALIGNMENT)
        } else {
            header_end
        };
        let end = usize::try_from(header & LENGTH_MASK)
            .ok()
            .and_then(|len| start.checked_add(len))
            .filter(|end| *end <= bytes.len());
        let Some(end) = end else {
            bail!("truncated bundle: section extends past end of file");
        };
        framed.push((kind, &bytes[start..end]));
        offset = end;
    }
    Ok(framed)
}

impl<'a> SectionReader<'a> {
    /// A reader over borrowed bytes; raw sections are copied out.
    pub(crate) fn new(bytes: &'a [u8], path: &Path) -> Result<Self> {
        let framed = frame_sections(bytes, path)?;
        let sections = framed
            .into_par_iter()
            .map(|(kind, payload)| {
                Ok(match kind {
                    SectionKind::Plain => Section::Bytes(Cow::Borrowed(payload)),
                    SectionKind::Raw => Section::Raw(payload),
                    SectionKind::Deflated => Section::Bytes(Cow::Owned(inflate_chunked(payload)?)),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            sections: sections.into_iter(),
            owner: None,
        })
    }

    /// A reader over shared bundle bytes; raw sections borrow them.
    pub(crate) fn shared(bytes: &'a BundleBytes, path: &Path) -> Result<Self> {
        let mut reader = Self::new(bytes.bytes(), path)?;
        reader.owner = Some(bytes.clone());
        Ok(reader)
    }

    /// Whether every section was read.
    pub(crate) fn is_at_end(&self) -> bool {
        self.sections.len() == 0
    }

    fn next_section(&mut self) -> Result<Cow<'a, [u8]>> {
        match self
            .sections
            .next()
            .context("truncated bundle: missing section")?
        {
            Section::Bytes(bytes) => Ok(bytes),
            Section::Raw(_) => bail!("bundle has a raw section where an encoded one belongs"),
        }
    }

    /// The next section, a raw array written by [`SectionWriter::write_raw`],
    /// as a column borrowing the bundle bytes (or a copy of them when the
    /// reader has no shared owner or the bytes are misaligned).
    pub(crate) fn read_raw<T: bytemuck::Pod>(&mut self) -> Result<Column<T>> {
        let Some(Section::Raw(bytes)) = self.sections.next() else {
            bail!("bundle is missing a raw array section");
        };
        if bytes.len() % size_of::<T>() != 0 {
            bail!("raw bundle section is not a whole number of values");
        }
        if let Some(owner) = &self.owner {
            let owner: Arc<dyn Any + Send + Sync> = owner.clone();
            // SAFETY: `bytes` lies in the bundle bytes `owner` holds: a
            // read-only map of a file that writers replace by rename and
            // never modify in place, or a buffer nothing mutates.
            if let Some(column) = unsafe { Column::from_shared(owner, bytes) } {
                return Ok(column);
            }
        }
        Ok(Column::from(bytemuck::pod_collect_to_vec::<u8, T>(bytes)))
    }

    pub(crate) fn read_bincode<T: DeserializeOwned>(&mut self) -> Result<T> {
        bincode::deserialize(&self.next_section()?).context("parsing bundle header section")
    }

    pub(crate) fn read_u32s(&mut self) -> Result<Vec<u32>> {
        codec::decode_u32s(&self.next_section()?)
    }

    pub(crate) fn read_i64s(&mut self) -> Result<Vec<i64>> {
        codec::decode_i64s(&self.next_section()?)
    }

    fn read_f64s(&mut self) -> Result<Vec<f64>> {
        codec::decode_f64s(&self.next_section()?)
    }

    fn read_interned<T: DeserializeOwned + Clone>(&mut self) -> Result<Vec<T>> {
        let table: Vec<T> = self.read_bincode()?;
        let indexes = self.read_u32s()?;
        indexes
            .into_iter()
            .map(|index| {
                table
                    .get(index as usize)
                    .cloned()
                    .context("interned record index out of range")
            })
            .collect()
    }
}

/// Size of one section of a bundle file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundleSectionSize {
    /// Bytes the section takes in the file, without its length prefix and
    /// alignment padding.
    pub stored_bytes: u64,
    /// Bytes of the section once inflated; equal to `stored_bytes` for a
    /// section that is not deflated.
    pub inflated_bytes: u64,
    /// Whether the section is a raw array that readers use from the
    /// memory-mapped file without decoding.
    pub raw: bool,
}

/// The sections of the bundle at `path`, in file order. The section order
/// is fixed per bundle type (see the writers in this module), so the sizes
/// show which column a bundle spends its bytes on.
pub fn bundle_section_sizes(path: &Path) -> Result<Vec<BundleSectionSize>> {
    let bytes = map_file(path)?;
    frame_sections(&bytes, path)?
        .into_iter()
        .map(|(kind, payload)| {
            let inflated_bytes = match kind {
                SectionKind::Deflated => {
                    let length = payload
                        .get(..8)
                        .context("truncated compressed bundle section")?;
                    u64::from_le_bytes(length.try_into().unwrap())
                }
                SectionKind::Plain | SectionKind::Raw => payload.len() as u64,
            };
            Ok(BundleSectionSize {
                stored_bytes: payload.len() as u64,
                inflated_bytes,
                raw: kind == SectionKind::Raw,
            })
        })
        .collect()
}

pub(crate) fn has_current_magic(path: &Path) -> bool {
    let mut magic = [0_u8; MAGIC_LEN];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .is_ok_and(|()| &magic == CURRENT_MAGIC)
}

/// The bytes of a whole file: a memory map, or on wasm, where files cannot
/// be mapped, a buffer the file was read into.
#[cfg(not(target_family = "wasm"))]
pub(crate) type FileBytes = MappedFile;
#[cfg(target_family = "wasm")]
pub(crate) type FileBytes = AlignedBytes;

/// Reads the file into memory. The buffer is allocated fallibly, so a file
/// that does not fit is an error the caller can report, not an abort.
#[cfg(target_family = "wasm")]
pub(crate) fn map_file(path: &Path) -> Result<FileBytes> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let size = file
        .metadata()
        .with_context(|| format!("reading metadata of {}", path.display()))?
        .len();
    let buffer = usize::try_from(size).ok().and_then(AlignedBytes::zeroed);
    let Some(mut bytes) = buffer else {
        bail!(
            "not enough memory to load {} ({} MB)",
            path.display(),
            size / (1 << 20)
        );
    };
    file.read_exact(&mut bytes)
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(bytes)
}

#[cfg(not(target_family = "wasm"))]
pub(crate) fn map_file(path: &Path) -> Result<FileBytes> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    // SAFETY: bundle writers replace files by renaming a complete temporary
    // file into place and never write to or truncate a published file, so
    // the mapped bytes do not change while mapped.
    unsafe { MappedFile::map(file) }.with_context(|| format!("memory-mapping {}", path.display()))
}

/// [`map_file`] as shared bundle bytes for [`SectionReader::shared`].
pub(crate) fn map_shared(path: &Path) -> Result<BundleBytes> {
    Ok(Arc::new(map_file(path)?))
}

/// `Option<u32>` as `i64` with `-1` for `None`, which the varint codecs
/// store in one byte.
fn option_u32_to_i64(value: Option<u32>) -> i64 {
    value.map_or(-1, i64::from)
}

fn i64_to_option_u32(value: i64) -> Result<Option<u32>> {
    if value == -1 {
        return Ok(None);
    }
    u32::try_from(value)
        .map(Some)
        .context("optional u32 column value out of range")
}

fn ensure_len(name: &str, actual: usize, expected: usize) -> Result<()> {
    if actual != expected {
        bail!("bundle column '{name}' has {actual} values, expected {expected}");
    }
    Ok(())
}

// --- Dataset acceleration bundle -----------------------------------------

#[derive(Serialize, Deserialize)]
struct AccelerationHeader {
    schema_version: u32,
    source_topology_bundle_id: CacheBundleId,
    algorithm: String,
    stats: netweevil_core::AccelerationBundleStats,
    hierarchy_key: u64,
}

pub(crate) fn write_acceleration_sectioned(
    path: &Path,
    bundle: &DatasetAccelerationBundle,
) -> Result<()> {
    let mut writer = SectionWriter::create(path)?;
    encode_acceleration(&mut writer, bundle)?;
    writer.finish()
}

const ACCELERATION_TAG: &str = "acceleration";

fn write_offsets(writer: &mut SectionWriter, offsets: &CsrOffsets, narrow: bool) -> Result<()> {
    match (offsets, narrow) {
        (CsrOffsets::Narrow(values), true) => writer.write_raw::<u32>(values),
        (CsrOffsets::Wide(values), false) => writer.write_raw::<u64>(values),
        (_, true) => bail!("acceleration offsets do not fit in 32 bits"),
        (_, false) => writer.write_raw::<u64>(&offsets.to_vec()),
    }
}

fn read_offsets(reader: &mut SectionReader<'_>, narrow: bool) -> Result<CsrOffsets> {
    Ok(if narrow {
        CsrOffsets::Narrow(reader.read_raw()?)
    } else {
        CsrOffsets::Wide(reader.read_raw()?)
    })
}

fn encode_acceleration(
    writer: &mut SectionWriter,
    bundle: &DatasetAccelerationBundle,
) -> Result<()> {
    let offsets = [
        &bundle.upward_first_out,
        &bundle.downward_first_in,
        &bundle.downward_first_out,
    ];
    let narrow = offsets.iter().all(|offsets| offsets.is_narrow());
    writer.write_bincode(&ACCELERATION_TAG)?;
    writer.write_bincode(&AccelerationHeader {
        schema_version: bundle.schema_version,
        source_topology_bundle_id: bundle.source_topology_bundle_id.clone(),
        algorithm: bundle.algorithm.clone(),
        stats: bundle.stats.clone(),
        hierarchy_key: bundle.hierarchy_key,
    })?;
    // Whether the three offset arrays are 32-bit.
    writer.write_bincode(&narrow)?;
    writer.write_raw::<u32>(&bundle.edge_order)?;
    writer.write_raw::<u32>(&bundle.edge_rank)?;
    write_offsets(writer, &bundle.upward_first_out, narrow)?;
    writer.write_raw::<u32>(&bundle.upward_head)?;
    write_offsets(writer, &bundle.downward_first_in, narrow)?;
    writer.write_raw::<u32>(&bundle.downward_tail)?;
    write_offsets(writer, &bundle.downward_first_out, narrow)?;
    writer.write_raw::<u32>(&bundle.downward_head)
}

/// Checks that `first_out` is a CSR offset array over `rows` rows whose
/// last offset addresses all of `items`.
fn ensure_csr(name: &str, first_out: &[u32], rows: usize, items: usize) -> Result<()> {
    ensure_len(name, first_out.len(), rows + 1)?;
    if first_out.first().is_some_and(|first| *first != 0)
        || first_out.last().map(|last| *last as usize) != Some(items)
    {
        bail!("bundle CSR '{name}' does not address its {items} entries");
    }
    Ok(())
}

pub(crate) fn read_acceleration_sectioned(
    bytes: &BundleBytes,
    path: &Path,
) -> Result<DatasetAccelerationBundle> {
    let mut reader = SectionReader::shared(bytes, path)?;
    let tag: String = reader.read_bincode()?;
    if tag != ACCELERATION_TAG {
        bail!("expected an acceleration bundle, found '{tag}'");
    }
    let header: AccelerationHeader = reader.read_bincode()?;
    if header.schema_version != ACCELERATION_BUNDLE_SCHEMA_VERSION {
        return Err(unsupported_format_error(path));
    }
    let narrow = reader.read_bincode::<bool>()?;
    let bundle = DatasetAccelerationBundle {
        schema_version: header.schema_version,
        source_topology_bundle_id: header.source_topology_bundle_id,
        algorithm: header.algorithm,
        stats: header.stats,
        hierarchy_key: header.hierarchy_key,
        edge_order: reader.read_raw()?,
        edge_rank: reader.read_raw()?,
        upward_first_out: read_offsets(&mut reader, narrow)?,
        upward_head: reader.read_raw()?,
        downward_first_in: read_offsets(&mut reader, narrow)?,
        downward_tail: reader.read_raw()?,
        downward_first_out: read_offsets(&mut reader, narrow)?,
        downward_head: reader.read_raw()?,
    };
    bundle.validate().map_err(anyhow::Error::msg)?;
    Ok(bundle)
}

// --- Edge-name bundle ----------------------------------------------------
//
// Names and guidance strings are front-coded tables; each guidance record
// field is a column of `string index + 1` (0 for absent), and the per-edge
// record index is a varint column that deflates to almost nothing on the
// many edges without guidance tags.

const GUIDANCE_FIELDS: usize = 8;

fn guidance_fields(record: &EdgeGuidance) -> [Option<u32>; GUIDANCE_FIELDS] {
    [
        record.reference,
        record.turn_lanes,
        record.destination,
        record.destination_ref,
        record.destination_street,
        record.junction_ref,
        record.junction_name,
        record.exit_to,
    ]
}

pub(crate) fn write_edge_names_sectioned(path: &Path, bundle: &EdgeNameBundle) -> Result<()> {
    let mut writer = SectionWriter::create(path)?;
    encode_edge_names(&mut writer, bundle)?;
    writer.finish()
}

fn encode_edge_names(writer: &mut SectionWriter, bundle: &EdgeNameBundle) -> Result<()> {
    bundle
        .validate(None)
        .map_err(|error| anyhow::anyhow!("invalid edge-name bundle: {error}"))?;
    writer.write_bincode(&"edge_names")?;
    writer.write_bincode(&EDGE_NAME_BUNDLE_SCHEMA_VERSION)?;
    writer.write_section(codec::encode_strings(&bundle.names))?;
    writer.write_section(codec::encode_strings(&bundle.strings))?;
    for field in 0..GUIDANCE_FIELDS {
        let column = bundle
            .guidance_records
            .iter()
            .map(|record| guidance_fields(record)[field].map_or(0, |index| index + 1))
            .collect::<Vec<_>>();
        writer.write_u32s(&column)?;
    }
    writer.write_u32s(&bundle.edge_guidance)
}

pub(crate) fn read_edge_names_sectioned(bytes: &[u8], path: &Path) -> Result<EdgeNameBundle> {
    let mut reader = SectionReader::new(bytes, path)?;
    let tag: String = reader.read_bincode()?;
    if tag != "edge_names" {
        bail!("expected an edge-name bundle, found '{tag}'");
    }
    if reader.read_bincode::<u32>()? != EDGE_NAME_BUNDLE_SCHEMA_VERSION {
        return Err(unsupported_format_error(path));
    }
    let names = codec::decode_strings(&reader.next_section()?)?;
    let strings = codec::decode_strings(&reader.next_section()?)?;
    let columns = (0..GUIDANCE_FIELDS)
        .map(|_| reader.read_u32s())
        .collect::<Result<Vec<_>>>()?;
    let record_count = columns[0].len();
    let field = |column: &[u32], record: usize| -> Result<Option<u32>> {
        let value = *column
            .get(record)
            .context("guidance record columns differ in length")?;
        Ok(value.checked_sub(1))
    };
    let guidance_records = (0..record_count)
        .map(|record| {
            Ok(EdgeGuidance {
                reference: field(&columns[0], record)?,
                turn_lanes: field(&columns[1], record)?,
                destination: field(&columns[2], record)?,
                destination_ref: field(&columns[3], record)?,
                destination_street: field(&columns[4], record)?,
                junction_ref: field(&columns[5], record)?,
                junction_name: field(&columns[6], record)?,
                exit_to: field(&columns[7], record)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    if columns.iter().any(|column| column.len() != record_count) {
        bail!("guidance record columns differ in length");
    }
    let bundle = EdgeNameBundle {
        names,
        strings,
        guidance_records,
        edge_guidance: reader.read_u32s()?,
    };
    bundle
        .validate(None)
        .map_err(|error| anyhow::anyhow!("invalid edge-name bundle: {error}"))?;
    Ok(bundle)
}

// --- Compiled profile bundle ----------------------------------------------
//
// Per-edge metrics, the customized CCH weight sets the compile produced
// (empty sets stay empty), keyed by the hierarchy they were customized on,
// and the search arrays of the routing engine.

#[derive(Serialize, Deserialize)]
struct CompiledProfileHeader {
    schema_version: u32,
    profile_id: String,
    mode: TravelMode,
    turn_costs: CompiledTurnCostConfig,
    source_topology_bundle_id: CacheBundleId,
    acceleration: Option<CompiledAccelerationHeader>,
    temporal: CompiledTemporalProfile,
    components: Vec<CompiledCostComponentHeader>,
    /// Number of component columns; components with equal values share one.
    component_columns: u32,
    routing_graph: Option<RoutingGraphHeader>,
}

#[derive(Serialize, Deserialize)]
struct CompiledAccelerationHeader {
    schema_version: u32,
    source_acceleration_bundle_id: CacheBundleId,
    source_hierarchy_key: u64,
    algorithm: String,
    cost_weights_overflow: bool,
}

#[derive(Serialize, Deserialize)]
struct CompiledCostComponentHeader {
    name: String,
    weight: f64,
    scales_with_travel_time: bool,
    overlay_name: Option<String>,
    invert_overlay: bool,
    column: u32,
}

/// Fingerprint of a stored array. Arrays of two bundles with equal
/// fingerprints and lengths hold the same values, which lets profiles on
/// one dataset share them without reading them.
fn fingerprint<T: bytemuck::Pod>(values: &[T]) -> u128 {
    twox_hash::XxHash3_128::oneshot(bytemuck::cast_slice(values))
}

/// The fingerprints of the routing graph arrays, in file order.
#[derive(Serialize, Deserialize)]
struct RoutingGraphHeader {
    turn_second_values: Vec<f64>,
    fingerprints: Vec<u128>,
}

const ROUTING_GRAPH_ARRAYS: usize = 14;

fn routing_graph_header(arrays: &RoutingGraphArrays) -> RoutingGraphHeader {
    let keyed =
        |column: &KeyedColumn<u32>| column.key.unwrap_or_else(|| fingerprint(&column.values));
    let fingerprints = (0..ROUTING_GRAPH_ARRAYS)
        .into_par_iter()
        .map(|index| match index {
            0 => keyed(&arrays.first_out),
            1 => keyed(&arrays.edge_order),
            2 => keyed(&arrays.incoming_first_out),
            3 => keyed(&arrays.incoming_edge_order),
            4 => fingerprint(&arrays.edge_costs.values),
            5 => keyed(&arrays.transition_first_out),
            6 => keyed(&arrays.transition_edges),
            7 => fingerprint(&arrays.transition_costs.values),
            8 => keyed(&arrays.reverse_transition_first_out),
            9 => keyed(&arrays.reverse_transition_edges),
            10 => keyed(&arrays.reverse_transition_forward),
            11 => fingerprint(&arrays.tree_nodes.values),
            12 => keyed(&arrays.tree_edges),
            _ => fingerprint(&arrays.turn_second_classes.values),
        })
        .collect();
    RoutingGraphHeader {
        turn_second_values: arrays.turn_second_values.clone(),
        fingerprints,
    }
}

/// Checks what readers of the arrays rely on without looking at it.
fn validate_routing_graph(arrays: &RoutingGraphArrays, edge_count: usize) -> Result<()> {
    let node_count = arrays.first_out.values.len().saturating_sub(1);
    arrays
        .validate(node_count, edge_count)
        .map_err(anyhow::Error::msg)?;
    let transitions = arrays.transition_edges.values.len();
    let ascending =
        |offsets: &KeyedColumn<u32>| offsets.values.par_windows(2).all(|pair| pair[0] <= pair[1]);
    let below = |indexes: &KeyedColumn<u32>, limit: usize| {
        indexes
            .values
            .par_iter()
            .all(|index| (*index as usize) < limit)
    };
    let nodes = &arrays.tree_nodes.values;
    let ids = arrays.tree_edges.values.len() as u64;
    let consistent = [
        &arrays.first_out,
        &arrays.incoming_first_out,
        &arrays.transition_first_out,
        &arrays.reverse_transition_first_out,
    ]
    .into_iter()
    .all(ascending)
        && [
            &arrays.edge_order,
            &arrays.incoming_edge_order,
            &arrays.transition_edges,
            &arrays.reverse_transition_edges,
            &arrays.tree_edges,
        ]
        .into_iter()
        .all(|edges| below(edges, edge_count))
        && below(&arrays.reverse_transition_forward, transitions)
        && arrays
            .turn_second_classes
            .values
            .par_iter()
            .all(|class| usize::from(*class) < arrays.turn_second_values.len())
        && nodes.par_iter().enumerate().all(|(index, node)| {
            if node.count == 0 {
                // Children follow their parent, so a descent ends.
                node.first as usize > index && (node.first as usize) + 1 < nodes.len()
            } else {
                u64::from(node.first) + u64::from(node.count) <= ids
            }
        });
    if !consistent {
        bail!("routing graph arrays are inconsistent");
    }
    Ok(())
}

fn write_routing_graph(writer: &mut SectionWriter, arrays: &RoutingGraphArrays) -> Result<()> {
    writer.write_raw(&arrays.first_out.values)?;
    writer.write_raw(&arrays.edge_order.values)?;
    writer.write_raw(&arrays.incoming_first_out.values)?;
    writer.write_raw(&arrays.incoming_edge_order.values)?;
    writer.write_raw(&arrays.edge_costs.values)?;
    writer.write_raw(&arrays.transition_first_out.values)?;
    writer.write_raw(&arrays.transition_edges.values)?;
    writer.write_raw(&arrays.transition_costs.values)?;
    writer.write_raw(&arrays.reverse_transition_first_out.values)?;
    writer.write_raw(&arrays.reverse_transition_edges.values)?;
    writer.write_raw(&arrays.reverse_transition_forward.values)?;
    writer.write_raw(&arrays.tree_nodes.values)?;
    writer.write_raw(&arrays.tree_edges.values)?;
    writer.write_raw(&arrays.turn_second_classes.values)
}

fn read_routing_graph(
    reader: &mut SectionReader<'_>,
    header: RoutingGraphHeader,
) -> Result<RoutingGraphArrays> {
    ensure_len(
        "routing graph fingerprints",
        header.fingerprints.len(),
        ROUTING_GRAPH_ARRAYS,
    )?;
    let mut keys = header.fingerprints.into_iter();
    fn next<T: bytemuck::Pod>(
        reader: &mut SectionReader<'_>,
        keys: &mut std::vec::IntoIter<u128>,
    ) -> Result<KeyedColumn<T>> {
        Ok(KeyedColumn {
            values: reader.read_raw()?,
            key: keys.next(),
        })
    }
    Ok(RoutingGraphArrays {
        first_out: next(reader, &mut keys)?,
        edge_order: next(reader, &mut keys)?,
        incoming_first_out: next(reader, &mut keys)?,
        incoming_edge_order: next(reader, &mut keys)?,
        edge_costs: next(reader, &mut keys)?,
        transition_first_out: next(reader, &mut keys)?,
        transition_edges: next(reader, &mut keys)?,
        transition_costs: next(reader, &mut keys)?,
        reverse_transition_first_out: next(reader, &mut keys)?,
        reverse_transition_edges: next(reader, &mut keys)?,
        reverse_transition_forward: next(reader, &mut keys)?,
        tree_nodes: next(reader, &mut keys)?,
        tree_edges: next(reader, &mut keys)?,
        turn_second_values: header.turn_second_values,
        turn_second_classes: next(reader, &mut keys)?,
    })
}

/// For each component, the index of its column among the distinct columns
/// of the profile: some components of a profile hold the same values.
fn distinct_component_columns(components: &[CompiledCostComponent]) -> (Vec<u32>, Vec<&[f32]>) {
    let bits = bytemuck::cast_slice::<f32, u32>;
    let mut distinct: Vec<&[f32]> = Vec::new();
    let indexes = components
        .iter()
        .map(|component| {
            let values: &[f32] = &component.edge_values;
            let index = distinct
                .iter()
                .position(|column| bits(column) == bits(values))
                .unwrap_or_else(|| {
                    distinct.push(values);
                    distinct.len() - 1
                });
            index as u32
        })
        .collect();
    (indexes, distinct)
}

pub(crate) fn write_compiled_profile_sectioned(
    path: &Path,
    bundle: &CompiledProfileBundle,
) -> Result<()> {
    let mut writer = SectionWriter::create(path)?;
    encode_compiled_profile(&mut writer, bundle)?;
    writer.finish()
}

fn encode_compiled_profile(
    writer: &mut SectionWriter,
    bundle: &CompiledProfileBundle,
) -> Result<()> {
    let edge_count = bundle.edge_metrics.len();
    for component in &bundle.components {
        ensure_len(
            "compiled profile component",
            component.edge_values.len(),
            edge_count,
        )?;
    }
    let (component_indexes, component_columns) = distinct_component_columns(&bundle.components);
    let routing_graph = bundle.routing_graph();
    if let Some(arrays) = routing_graph {
        validate_routing_graph(arrays, edge_count)?;
    }
    writer.write_bincode(&"compiled_profile")?;
    writer.write_bincode(&CompiledProfileHeader {
        schema_version: bundle.schema_version,
        profile_id: bundle.profile_id.clone(),
        mode: bundle.mode,
        turn_costs: bundle.turn_costs,
        source_topology_bundle_id: bundle.source_topology_bundle_id.clone(),
        acceleration: bundle
            .acceleration
            .as_ref()
            .map(|acceleration| CompiledAccelerationHeader {
                schema_version: acceleration.schema_version,
                source_acceleration_bundle_id: acceleration.source_acceleration_bundle_id.clone(),
                source_hierarchy_key: acceleration.source_hierarchy_key,
                algorithm: acceleration.algorithm.clone(),
                cost_weights_overflow: acceleration.has_cost_weight_overflow(),
            }),
        temporal: CompiledTemporalProfile {
            rules: Default::default(),
            ..bundle.temporal.clone()
        },
        components: bundle
            .components
            .iter()
            .zip(component_indexes)
            .map(|(component, column)| CompiledCostComponentHeader {
                name: component.name.clone(),
                weight: component.weight,
                scales_with_travel_time: component.scales_with_travel_time,
                overlay_name: component.overlay_name.clone(),
                invert_overlay: component.invert_overlay,
                column,
            })
            .collect(),
        component_columns: component_columns.len() as u32,
        routing_graph: routing_graph.map(routing_graph_header),
    })?;
    writer.write_raw(&bundle.edge_metrics)?;
    for column in component_columns {
        writer.write_raw(column)?;
    }
    let rules = &bundle.temporal.rules;
    rules
        .validate(bundle.edge_metrics.len())
        .map_err(anyhow::Error::msg)?;
    writer.write_bincode(&rules.rule_sets)?;
    writer.write_u32s(&rules.edges)?;
    writer.write_u32s(&rules.edge_rule_sets)?;
    bundle
        .vehicle
        .validate(bundle.edge_metrics.len(), bundle.components.len())
        .map_err(anyhow::Error::msg)?;
    writer.write_bincode(&bundle.vehicle)?;
    if let Some(acceleration) = &bundle.acceleration {
        for weights in [
            &acceleration.upward_weight,
            &acceleration.downward_weight,
            &acceleration.time_upward_weight,
            &acceleration.time_downward_weight,
            &acceleration.distance_upward_weight,
            &acceleration.distance_downward_weight,
        ] {
            writer.write_raw::<u32>(weights)?;
        }
    }
    if let Some(arrays) = routing_graph {
        write_routing_graph(writer, arrays)?;
    }
    // The lower-bound weight sets close the file when the profile has them.
    // A bundle without them ends here, as every bundle did before they
    // existed, so both kinds are read by one reader.
    if let Some(acceleration) = &bundle.acceleration
        && !acceleration.lower_bound_upward_weight.is_empty()
    {
        ensure_len(
            "lower-bound upward weights",
            acceleration.lower_bound_upward_weight.len(),
            acceleration.upward_weight.len(),
        )?;
        ensure_len(
            "lower-bound downward weights",
            acceleration.lower_bound_downward_weight.len(),
            acceleration.downward_weight.len(),
        )?;
        writer.write_raw::<u32>(&acceleration.lower_bound_upward_weight)?;
        writer.write_raw::<u32>(&acceleration.lower_bound_downward_weight)?;
    }
    Ok(())
}

pub(crate) fn read_compiled_profile_sectioned(
    bytes: &BundleBytes,
    path: &Path,
) -> Result<CompiledProfileBundle> {
    let mut reader = SectionReader::shared(bytes, path)?;
    let tag: String = reader.read_bincode()?;
    if tag != "compiled_profile" {
        bail!("expected a compiled profile bundle, found '{tag}'");
    }
    let header: CompiledProfileHeader = reader.read_bincode()?;
    if header.schema_version != COMPILED_PROFILE_BUNDLE_SCHEMA_VERSION {
        return Err(unsupported_format_error(path));
    }

    let edge_metrics: Column<CompiledEdgeMetric> = reader.read_raw()?;
    let columns = (0..header.component_columns)
        .map(|_| {
            let column: Column<f32> = reader.read_raw()?;
            ensure_len(
                "compiled profile component",
                column.len(),
                edge_metrics.len(),
            )?;
            Ok(column)
        })
        .collect::<Result<Vec<_>>>()?;
    let components = header
        .components
        .into_iter()
        .map(|component| {
            Ok(CompiledCostComponent {
                name: component.name,
                weight: component.weight,
                edge_values: columns
                    .get(component.column as usize)
                    .cloned()
                    .context("compiled profile component has no column")?,
                scales_with_travel_time: component.scales_with_travel_time,
                overlay_name: component.overlay_name,
                invert_overlay: component.invert_overlay,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut temporal = header.temporal;
    temporal.rules = CompiledTemporalRules {
        rule_sets: reader.read_bincode()?,
        edges: reader.read_u32s()?,
        edge_rule_sets: reader.read_u32s()?,
    };
    temporal
        .rules
        .validate(edge_metrics.len())
        .map_err(anyhow::Error::msg)?;
    let vehicle: CompiledVehicleExclusions = reader.read_bincode()?;
    vehicle
        .validate(edge_metrics.len(), components.len())
        .map_err(anyhow::Error::msg)?;

    let acceleration = header
        .acceleration
        .map(|acceleration| -> Result<_> {
            Ok(CompiledAcceleration {
                schema_version: acceleration.schema_version,
                source_acceleration_bundle_id: acceleration.source_acceleration_bundle_id,
                source_hierarchy_key: acceleration.source_hierarchy_key,
                algorithm: acceleration.algorithm,
                upward_weight: reader.read_raw()?,
                downward_weight: reader.read_raw()?,
                time_upward_weight: reader.read_raw()?,
                time_downward_weight: reader.read_raw()?,
                distance_upward_weight: reader.read_raw()?,
                distance_downward_weight: reader.read_raw()?,
                lower_bound_upward_weight: Column::new(),
                lower_bound_downward_weight: Column::new(),
                cost_weights_overflow: Some(acceleration.cost_weights_overflow),
            })
        })
        .transpose()?;
    let routing_graph = header
        .routing_graph
        .map(|graph| read_routing_graph(&mut reader, graph))
        .transpose()?;
    let mut acceleration = acceleration;
    if let Some(acceleration) = acceleration.as_mut()
        && !reader.is_at_end()
    {
        acceleration.lower_bound_upward_weight = reader.read_raw()?;
        acceleration.lower_bound_downward_weight = reader.read_raw()?;
        ensure_len(
            "lower-bound upward weights",
            acceleration.lower_bound_upward_weight.len(),
            acceleration.upward_weight.len(),
        )?;
        ensure_len(
            "lower-bound downward weights",
            acceleration.lower_bound_downward_weight.len(),
            acceleration.downward_weight.len(),
        )?;
    }

    let mut bundle = CompiledProfileBundle {
        schema_version: header.schema_version,
        profile_id: header.profile_id,
        metric_key: netweevil_core::fresh_metric_key(),
        mode: header.mode,
        turn_costs: header.turn_costs,
        components,
        temporal,
        source_topology_bundle_id: header.source_topology_bundle_id,
        acceleration,
        edge_metrics,
        vehicle,
        stored_routing_graph: None,
    };
    if let Some(arrays) = routing_graph {
        bundle.attach_routing_graph(arrays);
    }
    Ok(bundle)
}

// --- Source snapshot bundle -------------------------------------------------

#[derive(Serialize, Deserialize)]
struct SourceSnapshotHeader {
    schema_version: u32,
    source_topology_bundle_id: CacheBundleId,
    names: Vec<String>,
}

pub(crate) fn write_source_snapshot_sectioned<W: Serialize, R: Serialize, E: Serialize>(
    path: &Path,
    snapshot: &crate::SourceSnapshot<W, R, E>,
) -> Result<()> {
    let other_nodes = snapshot.other_node_ids.len();
    ensure_len(
        "other node longitudes",
        snapshot.other_node_lon_e7.len(),
        other_nodes,
    )?;
    ensure_len(
        "other node latitudes",
        snapshot.other_node_lat_e7.len(),
        other_nodes,
    )?;
    let ways = snapshot.way_ids.len();
    ensure_len("way node counts", snapshot.way_node_counts.len(), ways)?;
    ensure_len("way names", snapshot.way_name_indexes.len(), ways)?;
    ensure_len("way attributes", snapshot.way_attributes.len(), ways)?;
    let node_refs = snapshot
        .way_node_counts
        .iter()
        .map(|count| *count as usize)
        .sum::<usize>();
    ensure_len("way node ids", snapshot.way_node_ids.len(), node_refs)?;

    let mut writer = SectionWriter::create(path)?;
    writer.write_bincode(&"source_snapshot")?;
    writer.write_bincode(&SourceSnapshotHeader {
        schema_version: snapshot.schema_version,
        source_topology_bundle_id: snapshot.source_topology_bundle_id.clone(),
        names: snapshot.names.clone(),
    })?;
    let widen = |values: &[i32]| {
        values
            .iter()
            .map(|value| i64::from(*value))
            .collect::<Vec<_>>()
    };
    writer.write_i64s(&snapshot.topology_node_ids)?;
    writer.write_i64s(&snapshot.other_node_ids)?;
    writer.write_i64s(&widen(&snapshot.other_node_lon_e7))?;
    writer.write_i64s(&widen(&snapshot.other_node_lat_e7))?;
    writer.write_i64s(&snapshot.traffic_signal_node_ids)?;
    writer.write_i64s(&snapshot.way_ids)?;
    writer.write_u32s(&snapshot.way_node_counts)?;
    writer.write_i64s(&snapshot.way_node_ids)?;
    writer.write_i64s(
        &snapshot
            .way_name_indexes
            .iter()
            .map(|index| option_u32_to_i64(*index))
            .collect::<Vec<_>>(),
    )?;
    // Classified way records repeat heavily across a network.
    writer.write_interned(&snapshot.way_attributes)?;
    writer.write_bincode(&snapshot.restrictions)?;
    ensure_len(
        "other way node counts",
        snapshot.other_way_node_counts.len(),
        snapshot.other_way_ids.len(),
    )?;
    ensure_len(
        "other way node ids",
        snapshot.other_way_node_ids.len(),
        snapshot
            .other_way_node_counts
            .iter()
            .map(|count| *count as usize)
            .sum(),
    )?;
    writer.write_i64s(&snapshot.other_way_ids)?;
    writer.write_u32s(&snapshot.other_way_node_counts)?;
    writer.write_i64s(&snapshot.other_way_node_ids)?;
    writer.write_i64s(&snapshot.other_relation_ids)?;
    writer.write_bincode(&snapshot.extras)?;
    writer.finish()
}

pub(crate) fn read_source_snapshot_sectioned<W, R, E>(
    bytes: &[u8],
    path: &Path,
) -> Result<crate::SourceSnapshot<W, R, E>>
where
    W: DeserializeOwned + Clone,
    R: DeserializeOwned,
    E: DeserializeOwned,
{
    let mut reader = SectionReader::new(bytes, path)?;
    let tag: String = reader.read_bincode()?;
    if tag != "source_snapshot" {
        bail!("expected a source snapshot bundle, found '{tag}'");
    }
    let header: SourceSnapshotHeader = reader.read_bincode()?;
    if header.schema_version != crate::SOURCE_SNAPSHOT_SCHEMA_VERSION {
        return Err(unsupported_format_error(path));
    }
    let narrow = |values: Vec<i64>| -> Result<Vec<i32>> {
        values
            .into_iter()
            .map(|value| i32::try_from(value).context("source coordinate out of range"))
            .collect()
    };
    let topology_node_ids = reader.read_i64s()?;
    let other_node_ids = reader.read_i64s()?;
    let other_node_lon_e7 = narrow(reader.read_i64s()?)?;
    let other_node_lat_e7 = narrow(reader.read_i64s()?)?;
    ensure_len(
        "other node longitudes",
        other_node_lon_e7.len(),
        other_node_ids.len(),
    )?;
    ensure_len(
        "other node latitudes",
        other_node_lat_e7.len(),
        other_node_ids.len(),
    )?;
    let traffic_signal_node_ids = reader.read_i64s()?;
    let way_ids = reader.read_i64s()?;
    let way_node_counts = reader.read_u32s()?;
    let way_node_ids = reader.read_i64s()?;
    let way_name_indexes = reader
        .read_i64s()?
        .into_iter()
        .map(i64_to_option_u32)
        .collect::<Result<Vec<_>>>()?;
    let way_attributes: Vec<W> = reader.read_interned()?;
    for (name, len) in [
        ("way node counts", way_node_counts.len()),
        ("way names", way_name_indexes.len()),
        ("way attributes", way_attributes.len()),
    ] {
        ensure_len(name, len, way_ids.len())?;
    }
    let node_refs = way_node_counts
        .iter()
        .map(|count| *count as usize)
        .sum::<usize>();
    ensure_len("way node ids", way_node_ids.len(), node_refs)?;
    if way_name_indexes
        .iter()
        .flatten()
        .any(|index| *index as usize >= header.names.len())
    {
        bail!("source snapshot way name index out of range");
    }
    let restrictions: Vec<R> = reader.read_bincode()?;
    let other_way_ids = reader.read_i64s()?;
    let other_way_node_counts = reader.read_u32s()?;
    let other_way_node_ids = reader.read_i64s()?;
    ensure_len(
        "other way node counts",
        other_way_node_counts.len(),
        other_way_ids.len(),
    )?;
    ensure_len(
        "other way node ids",
        other_way_node_ids.len(),
        other_way_node_counts
            .iter()
            .map(|count| *count as usize)
            .sum(),
    )?;
    let other_relation_ids = reader.read_i64s()?;
    let extras: E = reader.read_bincode()?;
    Ok(crate::SourceSnapshot {
        schema_version: header.schema_version,
        source_topology_bundle_id: header.source_topology_bundle_id,
        topology_node_ids,
        other_node_ids,
        other_node_lon_e7,
        other_node_lat_e7,
        traffic_signal_node_ids,
        way_ids,
        way_node_counts,
        way_node_ids,
        way_name_indexes,
        names: header.names,
        way_attributes,
        restrictions,
        other_way_ids,
        other_way_node_counts,
        other_way_node_ids,
        other_relation_ids,
        extras,
    })
}

// --- Topology bundle --------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct TopologyHeader {
    schema_version: u32,
    source_path: String,
    turn_restrictions: Vec<netweevil_core::TurnRestriction>,
    names: Vec<String>,
    node_count: u64,
    edge_count: u64,
    admin_source: Option<netweevil_core::AdminBoundarySource>,
    admin_areas: Vec<netweevil_core::AdminArea>,
    timezones: Vec<String>,
    dem: Option<netweevil_core::DemImportSummary>,
}

/// Column kind of one feature-attribute column; the data follows in
/// codec sections.
#[derive(Serialize, Deserialize)]
enum FeatureColumnKind {
    Boolean,
    Integer,
    Float,
    String,
    Json,
}

#[derive(Serialize, Deserialize)]
struct FeatureTableHeader {
    row_count: u32,
    strings: Vec<String>,
    columns: Vec<(FeatureAttributeDefinition, FeatureColumnKind)>,
}

fn present_flags<T>(values: &[Option<T>]) -> Vec<u32> {
    values
        .iter()
        .map(|value| u32::from(value.is_some()))
        .collect()
}

fn write_feature_attributes(
    writer: &mut SectionWriter,
    table: &FeatureAttributeTable,
) -> Result<()> {
    writer.write_bincode(&FeatureTableHeader {
        row_count: table.row_count,
        strings: table.strings.clone(),
        columns: table
            .columns
            .iter()
            .map(|column| {
                let kind = match column.data {
                    FeatureAttributeColumnData::Boolean(_) => FeatureColumnKind::Boolean,
                    FeatureAttributeColumnData::Integer(_) => FeatureColumnKind::Integer,
                    FeatureAttributeColumnData::Float(_) => FeatureColumnKind::Float,
                    FeatureAttributeColumnData::String(_) => FeatureColumnKind::String,
                    FeatureAttributeColumnData::Json(_) => FeatureColumnKind::Json,
                };
                (column.definition.clone(), kind)
            })
            .collect(),
    })?;
    for column in &table.columns {
        match &column.data {
            FeatureAttributeColumnData::Boolean(values) => {
                let coded: Vec<u32> = values
                    .iter()
                    .map(|value| value.map_or(0, |value| 1 + u32::from(value)))
                    .collect();
                writer.write_u32s(&coded)?;
            }
            FeatureAttributeColumnData::Integer(values) => {
                writer.write_u32s(&present_flags(values))?;
                writer.write_i64s(&values.iter().flatten().copied().collect::<Vec<_>>())?;
            }
            FeatureAttributeColumnData::Float(values) => {
                writer.write_u32s(&present_flags(values))?;
                writer.write_f64s(&values.iter().flatten().copied().collect::<Vec<_>>())?;
            }
            FeatureAttributeColumnData::String(values)
            | FeatureAttributeColumnData::Json(values) => {
                let coded: Vec<i64> = values
                    .iter()
                    .map(|value| option_u32_to_i64(*value))
                    .collect();
                writer.write_i64s(&coded)?;
            }
        }
    }
    Ok(())
}

fn read_present<T>(flags: &[u32], values: Vec<T>) -> Result<Vec<Option<T>>> {
    let mut values = values.into_iter();
    let column = flags
        .iter()
        .map(|flag| match flag {
            0 => Ok(None),
            1 => values
                .next()
                .map(Some)
                .context("feature attribute column is missing values"),
            _ => bail!("invalid feature attribute presence flag"),
        })
        .collect::<Result<Vec<_>>>()?;
    if values.next().is_some() {
        bail!("feature attribute column has surplus values");
    }
    Ok(column)
}

fn read_feature_attributes(reader: &mut SectionReader<'_>) -> Result<FeatureAttributeTable> {
    let header: FeatureTableHeader = reader.read_bincode()?;
    let mut columns = Vec::with_capacity(header.columns.len());
    for (definition, kind) in header.columns {
        let data = match kind {
            FeatureColumnKind::Boolean => FeatureAttributeColumnData::Boolean(
                reader
                    .read_u32s()?
                    .into_iter()
                    .map(|value| match value {
                        0 => Ok(None),
                        1 => Ok(Some(false)),
                        2 => Ok(Some(true)),
                        _ => bail!("invalid boolean feature attribute"),
                    })
                    .collect::<Result<_>>()?,
            ),
            FeatureColumnKind::Integer => {
                let flags = reader.read_u32s()?;
                FeatureAttributeColumnData::Integer(read_present(&flags, reader.read_i64s()?)?)
            }
            FeatureColumnKind::Float => {
                let flags = reader.read_u32s()?;
                FeatureAttributeColumnData::Float(read_present(&flags, reader.read_f64s()?)?)
            }
            FeatureColumnKind::String | FeatureColumnKind::Json => {
                let values = reader
                    .read_i64s()?
                    .into_iter()
                    .map(i64_to_option_u32)
                    .collect::<Result<Vec<_>>>()?;
                if matches!(kind, FeatureColumnKind::String) {
                    FeatureAttributeColumnData::String(values)
                } else {
                    FeatureAttributeColumnData::Json(values)
                }
            }
        };
        columns.push(FeatureAttributeColumn { definition, data });
    }
    Ok(FeatureAttributeTable {
        row_count: header.row_count,
        strings: header.strings,
        columns,
    })
}

/// Checks the edge-based adjacency of a topology: both CSRs, or none at
/// all for a topology built without one.
fn ensure_edge_based_topology(
    topology: &EdgeBasedTopology,
    node_count: usize,
    edge_count: usize,
) -> Result<()> {
    if *topology == EdgeBasedTopology::default() {
        return Ok(());
    }
    ensure_csr(
        "node out-edges",
        &topology.node_first_out,
        node_count,
        topology.node_edge_order.len(),
    )?;
    ensure_csr(
        "edge transitions",
        &topology.edge_transition_first_out,
        edge_count,
        topology.edge_transition_edges.len(),
    )
}

pub(crate) fn write_topology_sectioned(path: &Path, bundle: &TopologyBundle) -> Result<()> {
    let mut writer = SectionWriter::create(path)?;
    encode_topology(&mut writer, bundle)?;
    writer.finish()
}

const TOPOLOGY_TAG: &str = "topology";

/// The fields of a [`NodeSpatialIndex`] besides its arrays.
#[derive(Serialize, Deserialize)]
struct SpatialIndexHeader {
    bounds: TopologyBounds,
    columns: u32,
    rows: u32,
    cell_width_deg: f64,
    cell_height_deg: f64,
}

/// Checks everything readers rely on without looking at it: lengths, and
/// that every stored index refers to something.
fn validate_topology(bundle: &TopologyBundle) -> Result<()> {
    let layers = &bundle.edge_layers;
    let node_count = bundle.nodes.len();
    let edge_count = layers.routing.len();
    layers.validate().map_err(anyhow::Error::msg)?;
    layers
        .shapes
        .validate(edge_count)
        .map_err(anyhow::Error::msg)?;
    layers
        .vehicle_restrictions
        .validate(edge_count)
        .map_err(anyhow::Error::msg)?;
    if layers
        .routing
        .par_iter()
        .any(|edge| edge.from.0 as usize >= node_count || edge.to.0 as usize >= node_count)
    {
        bail!("topology edge references a missing node");
    }
    let adjacency = &bundle.edge_based_topology;
    ensure_edge_based_topology(adjacency, node_count, edge_count)?;
    let ascending = |offsets: &[u32]| offsets.par_windows(2).all(|pair| pair[0] <= pair[1]);
    let edges_exist = |edges: &[u32]| edges.par_iter().all(|edge| (*edge as usize) < edge_count);
    if !ascending(&adjacency.node_first_out)
        || !ascending(&adjacency.edge_transition_first_out)
        || !edges_exist(&adjacency.node_edge_order)
        || !edges_exist(&adjacency.edge_transition_edges)
    {
        bail!("topology adjacency is inconsistent");
    }
    if let Some(index) = &bundle.spatial_index {
        ensure_len(
            "spatial index cells",
            index.cells.len(),
            index.columns as usize * index.rows as usize,
        )?;
        let nodes_exist = index
            .node_ids
            .par_iter()
            .all(|node| (*node as usize) < node_count);
        let cells_fit = index.cells.par_iter().all(|cell| {
            u64::from(cell.node_start) + u64::from(cell.node_len) <= index.node_ids.len() as u64
        });
        if !nodes_exist || !cells_fit {
            bail!("node spatial index is inconsistent");
        }
    }
    ensure_optional_columns(bundle)
}

/// Checks the length of the columns that are empty when the layer they
/// belong to was not imported.
fn ensure_optional_columns(bundle: &TopologyBundle) -> Result<()> {
    let node_count = bundle.nodes.len();
    let edge_count = bundle.edge_layers.routing.len();
    let regions = &bundle.regions;
    let elevation = &bundle.elevation;
    for (name, len, expected) in [
        (
            "edge components",
            bundle.edge_component_ids.len(),
            edge_count,
        ),
        (
            "node admin areas",
            regions.node_admin_area.len(),
            node_count,
        ),
        ("node timezones", regions.node_timezone.len(), node_count),
        (
            "edge uphill grades",
            elevation.edge_max_uphill_permille.len(),
            edge_count,
        ),
        (
            "edge downhill grades",
            elevation.edge_max_downhill_permille.len(),
            edge_count,
        ),
    ] {
        if len != 0 {
            ensure_len(name, len, expected)?;
        }
    }
    Ok(())
}

fn encode_topology(writer: &mut SectionWriter, bundle: &TopologyBundle) -> Result<()> {
    validate_topology(bundle)?;
    let layers = &bundle.edge_layers;
    let routing = &layers.routing;
    writer.write_bincode(&TOPOLOGY_TAG)?;
    writer.write_bincode(&TopologyHeader {
        schema_version: bundle.schema_version,
        source_path: bundle.source_path.clone(),
        turn_restrictions: bundle.turn_restrictions.clone(),
        names: bundle.names.clone(),
        node_count: bundle.nodes.len() as u64,
        edge_count: routing.len() as u64,
        admin_source: bundle.regions.admin_source.clone(),
        admin_areas: bundle.regions.admin_areas.clone(),
        timezones: bundle.regions.timezones.clone(),
        dem: bundle.elevation.dem.clone(),
    })?;

    writer.write_raw(&bundle.nodes)?;
    let index = bundle.spatial_index.as_ref();
    writer.write_bincode(&index.map(|index| SpatialIndexHeader {
        bounds: index.bounds,
        columns: index.columns,
        rows: index.rows,
        cell_width_deg: index.cell_width_deg,
        cell_height_deg: index.cell_height_deg,
    }))?;
    writer.write_raw(index.map_or(&[][..], |index| &index.cells))?;
    writer.write_raw(index.map_or(&[][..], |index| &index.node_ids))?;

    writer.write_raw(routing)?;
    writer.write_raw(&layers.source_way_ids)?;
    // A column that holds one value for every edge is left empty when its
    // accessor gives that value for an empty column.
    let flat = [&layers.ascent_m, &layers.descent_m]
        .iter()
        .all(|values| values.par_iter().all(|value| value.to_bits() == 0));
    for values in [&layers.ascent_m, &layers.descent_m] {
        writer.write_raw(if flat { &[][..] } else { values })?;
    }
    let no_features = layers
        .feature_rows
        .par_iter()
        .all(|row| *row == NO_FEATURE_ROW);
    writer.write_raw(if no_features {
        &[][..]
    } else {
        &layers.feature_rows
    })?;
    writer.write_raw(&layers.source_directions)?;

    // Profile attribute rows are interned; names are a sentinel column.
    writer.write_bincode(&layers.profile_rows())?;
    writer.write_raw(layers.profile_row_index())?;
    writer.write_raw(&layers.name_indexes)?;
    // Physical vehicle restrictions are sparse: a small record table plus
    // edge-sorted rows, which delta-encode to about a byte each.
    let vehicle_restrictions = &layers.vehicle_restrictions;
    writer.write_bincode(&vehicle_restrictions.restrictions)?;
    writer.write_u32s(&vehicle_restrictions.edges)?;
    writer.write_u32s(&vehicle_restrictions.edge_restrictions)?;

    let adjacency = &bundle.edge_based_topology;
    for column in [
        &adjacency.node_first_out,
        &adjacency.node_edge_order,
        &adjacency.edge_transition_first_out,
        &adjacency.edge_transition_edges,
    ] {
        writer.write_raw(column)?;
    }
    let node_components = &bundle.node_component_ids;
    writer.write_raw(node_components)?;
    let edge_components = &bundle.edge_component_ids;
    let from_tail = edge_components
        .par_iter()
        .zip(routing.par_iter())
        .all(|(component, edge)| node_components.get(edge.from.0 as usize) == Some(component));
    writer.write_raw(if from_tail { &[][..] } else { edge_components })?;
    write_feature_attributes(writer, &bundle.feature_attributes)?;
    writer.write_bincode(&bundle.temporal_rule_sets)?;

    // Empty when the layer was not imported.
    writer.write_raw(&bundle.regions.node_admin_area)?;
    writer.write_raw(&bundle.regions.node_timezone)?;
    writer.write_raw(&bundle.elevation.edge_max_uphill_permille)?;
    writer.write_raw(&bundle.elevation.edge_max_downhill_permille)?;
    let (edge_rows, first_point, lon_e7, lat_e7, share, z) = layers.shapes.columns();
    writer.write_raw(edge_rows)?;
    writer.write_raw(first_point)?;
    writer.write_raw(lon_e7)?;
    writer.write_raw(lat_e7)?;
    writer.write_raw(share)?;
    writer.write_raw(z)
}

pub(crate) fn read_topology_sectioned(bytes: &BundleBytes, path: &Path) -> Result<TopologyBundle> {
    let mut reader = SectionReader::shared(bytes, path)?;
    let tag: String = reader.read_bincode()?;
    if tag != TOPOLOGY_TAG {
        bail!("expected a topology bundle, found '{tag}'");
    }
    let header: TopologyHeader = reader.read_bincode()?;
    if header.schema_version != TOPOLOGY_BUNDLE_SCHEMA_VERSION {
        return Err(unsupported_format_error(path));
    }
    let node_count = usize::try_from(header.node_count).context("node count overflow")?;
    let edge_count = usize::try_from(header.edge_count).context("edge count overflow")?;

    let nodes = reader.read_raw()?;
    ensure_len("nodes", nodes.len(), node_count)?;
    let index_header: Option<SpatialIndexHeader> = reader.read_bincode()?;
    let cells = reader.read_raw()?;
    let node_ids = reader.read_raw()?;
    let spatial_index = index_header
        .map(|index| -> Result<_> {
            ensure_len(
                "spatial index cells",
                cells.len(),
                index.columns as usize * index.rows as usize,
            )?;
            Ok(NodeSpatialIndex {
                bounds: index.bounds,
                columns: index.columns,
                rows: index.rows,
                cell_width_deg: index.cell_width_deg,
                cell_height_deg: index.cell_height_deg,
                cells,
                node_ids,
            })
        })
        .transpose()?;

    let mut edge_layers = TopologyEdgeLayers::default();
    edge_layers.routing = reader.read_raw()?;
    ensure_len("routing edges", edge_layers.routing.len(), edge_count)?;
    edge_layers.source_way_ids = reader.read_raw()?;
    edge_layers.ascent_m = reader.read_raw()?;
    edge_layers.descent_m = reader.read_raw()?;
    edge_layers.feature_rows = reader.read_raw()?;
    edge_layers.source_directions = reader.read_raw()?;
    let profile_rows: Vec<EdgeProfileAttributes> = reader.read_bincode()?;
    edge_layers.set_profile_columns(profile_rows, reader.read_raw::<u32>()?);
    edge_layers.name_indexes = reader.read_raw()?;
    edge_layers.vehicle_restrictions = VehicleRestrictionTable {
        restrictions: reader.read_bincode()?,
        edges: reader.read_u32s()?,
        edge_restrictions: reader.read_u32s()?,
    };
    edge_layers
        .vehicle_restrictions
        .validate(edge_count)
        .map_err(anyhow::Error::msg)?;
    edge_layers.validate_lengths().map_err(anyhow::Error::msg)?;

    let edge_based_topology = EdgeBasedTopology {
        node_first_out: reader.read_raw()?,
        node_edge_order: reader.read_raw()?,
        edge_transition_first_out: reader.read_raw()?,
        edge_transition_edges: reader.read_raw()?,
        rows: Default::default(),
    };
    ensure_edge_based_topology(&edge_based_topology, node_count, edge_count)?;
    let node_component_ids = reader.read_raw()?;
    let edge_component_ids = reader.read_raw()?;
    let feature_attributes = read_feature_attributes(&mut reader)?;
    let temporal_rule_sets = reader.read_bincode()?;
    let regions = netweevil_core::TopologyRegions {
        admin_source: header.admin_source,
        admin_areas: header.admin_areas,
        node_admin_area: reader.read_raw()?,
        timezones: header.timezones,
        node_timezone: reader.read_raw()?,
    };
    let elevation = netweevil_core::TopologyElevation {
        dem: header.dem,
        edge_max_uphill_permille: reader.read_raw()?,
        edge_max_downhill_permille: reader.read_raw()?,
    };
    edge_layers.shapes = netweevil_core::EdgeShapes::from_columns(
        reader.read_raw()?,
        reader.read_raw()?,
        reader.read_raw()?,
        reader.read_raw()?,
        reader.read_raw()?,
        reader.read_raw()?,
        edge_count,
    )
    .map_err(anyhow::Error::msg)?;

    let bundle = TopologyBundle {
        schema_version: header.schema_version,
        source_path: header.source_path,
        nodes,
        edge_layers,
        turn_restrictions: header.turn_restrictions,
        names: header.names,
        edge_based_topology,
        spatial_index,
        node_component_ids,
        edge_component_ids,
        feature_attributes,
        temporal_rule_sets,
        regions,
        elevation,
    };
    ensure_optional_columns(&bundle)?;
    Ok(bundle)
}

// --- Elevation raster bundle ----------------------------------------------
//
// A cropped DEM kept for runtime height queries. Tiles are independent
// sections (whole decimetres, `NaN` nodata) so a reader inflates and decodes
// only the tiles a query touches.

pub(crate) fn write_elevation_raster_sectioned(
    path: &Path,
    header: &ElevationRasterHeader,
    tiles: &[Vec<f64>],
) -> Result<()> {
    if tiles.len() != header.tile_count() {
        bail!(
            "elevation raster has {} tiles, expected {}",
            tiles.len(),
            header.tile_count()
        );
    }
    let mut writer = SectionWriter::create(path)?;
    writer.write_bincode(&"elevation")?;
    writer.write_bincode(header)?;
    for tile in tiles {
        writer.write_f64s(tile)?;
    }
    writer.finish()
}

/// Lazily decoded elevation raster bundle backed by a memory map.
pub struct ElevationRasterReader {
    mmap: FileBytes,
    header: ElevationRasterHeader,
    /// Byte range and deflate flag of each tile section within `mmap`.
    tiles: Vec<(bool, std::ops::Range<usize>)>,
}

impl ElevationRasterReader {
    pub fn open(path: &Path) -> Result<Self> {
        let mmap = map_file(path)?;
        let base = mmap.as_ptr() as usize;
        let framed = frame_sections(&mmap, path)?;
        let mut sections = framed.into_iter();
        let mut next = |what: &str| {
            sections
                .next()
                .with_context(|| format!("elevation raster is missing its {what}"))
        };
        let (kind, tag) = next("tag")?;
        if kind != SectionKind::Plain
            || bincode::deserialize::<String>(tag).ok().as_deref() != Some("elevation")
        {
            bail!("{} is not an elevation raster bundle", path.display());
        }
        let (kind, header) = next("header")?;
        if kind != SectionKind::Plain {
            bail!("elevation raster header must not be compressed");
        }
        let header: ElevationRasterHeader =
            bincode::deserialize(header).context("parsing elevation raster header")?;
        if header.schema_version != ELEVATION_RASTER_SCHEMA_VERSION {
            return Err(unsupported_format_error(path));
        }
        let tiles = sections
            .map(|(kind, payload)| {
                let start = payload.as_ptr() as usize - base;
                (kind == SectionKind::Deflated, start..start + payload.len())
            })
            .collect::<Vec<_>>();
        if tiles.len() != header.tile_count() {
            bail!(
                "elevation raster has {} tiles, expected {}",
                tiles.len(),
                header.tile_count()
            );
        }
        Ok(Self {
            mmap,
            header,
            tiles,
        })
    }

    pub fn header(&self) -> &ElevationRasterHeader {
        &self.header
    }

    /// Row-major heights of one tile (`NaN` for nodata); see
    /// [`ElevationRasterHeader::tile_dimensions`].
    pub fn tile(&self, tile_index: usize) -> Result<Vec<f32>> {
        let (deflated, range) = self
            .tiles
            .get(tile_index)
            .with_context(|| format!("elevation tile {tile_index} out of range"))?;
        let payload = &self.mmap[range.clone()];
        let values = if *deflated {
            codec::decode_f64s(&inflate_chunked(payload)?)?
        } else {
            codec::decode_f64s(payload)?
        };
        let (columns, rows) = self.header.tile_dimensions(tile_index);
        ensure_len("elevation tile", values.len(), columns * rows)?;
        Ok(values.into_iter().map(|value| value as f32).collect())
    }
}

#[cfg(test)]
mod tests;
