//! Compact sectioned bundle format.
//!
//! Small and enum-heavy fields live in bincode sections; numeric columns use
//! the lossless encodings in [`crate::codec`] (constant, identity, delta and
//! varint, fixed-point coordinates, interned records). Structures that can be
//! rebuilt from other columns (spatial grid, edge components) are recomputed
//! at load whenever the writer verified that the rebuild reproduces them
//! exactly; otherwise they are stored.
//!
//! Large fixed-width arrays that queries read directly (the CCH hierarchy,
//! customized weights, the edge-transition CSR) are raw sections instead:
//! little-endian values, uncompressed and 64-byte aligned within the file, so
//! a reader hands them out as [`Column`]s borrowing the memory-mapped file.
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
use memmap2::Mmap;
use netweevil_core::{
    ACCELERATION_BUNDLE_SCHEMA_VERSION, COMPILED_PROFILE_BUNDLE_SCHEMA_VERSION, CacheBundleId,
    Column, CompiledAcceleration, CompiledCostComponent, CompiledEdgeMetric, CompiledProfileBundle,
    CompiledTemporalProfile, CompiledTemporalRules, CompiledTurnCostConfig,
    CompiledVehicleExclusions, CsrOffsets, DatasetAccelerationBundle,
    EDGE_NAME_BUNDLE_SCHEMA_VERSION, ELEVATION_RASTER_SCHEMA_VERSION, EdgeBasedTopology,
    EdgeGuidance, EdgeNameBundle, EdgeProfileAttributes, ElevationRasterHeader,
    FeatureAttributeColumn, FeatureAttributeColumnData, FeatureAttributeDefinition,
    FeatureAttributeTable, NodeId, NodeSpatialIndex, RoutingEdge, TOPOLOGY_BUNDLE_SCHEMA_VERSION,
    TopologyBundle, TopologyEdgeLayers, TopologyNode, TravelMode, VehicleRestrictionTable,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::codec;

/// The magic every bundle carries. Files that do not start with it are
/// rejected; there is no second format to fall back to.
const CURRENT_MAGIC: &[u8; 8] = b"NWSECB08";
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

    fn write_f32s(&mut self, values: &[f32]) -> Result<()> {
        self.write_section(codec::encode_f32s(values))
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
impl SharedBytes for Mmap {
    fn bytes(&self) -> &[u8] {
        self
    }
}

impl SharedBytes for Vec<u8> {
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

    /// Moves the next `count` sections into their own reader, so they can
    /// be decoded on another thread.
    fn take(&mut self, count: usize) -> Result<SectionReader<'a>> {
        let sections = (0..count)
            .map(|_| {
                self.sections
                    .next()
                    .context("truncated bundle: missing section")
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(SectionReader {
            sections: sections.into_iter(),
            owner: self.owner.clone(),
        })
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

    fn read_f32s(&mut self) -> Result<Vec<f32>> {
        codec::decode_f32s(&self.next_section()?)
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
pub(crate) type FileBytes = Mmap;
#[cfg(target_family = "wasm")]
pub(crate) type FileBytes = Vec<u8>;

/// Reads the file into memory. The buffer is reserved fallibly, so a file
/// that does not fit is an error the caller can report, not an abort.
#[cfg(target_family = "wasm")]
pub(crate) fn map_file(path: &Path) -> Result<FileBytes> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let size = file
        .metadata()
        .with_context(|| format!("reading metadata of {}", path.display()))?
        .len();
    let mut bytes = Vec::new();
    let reserved = usize::try_from(size)
        .ok()
        .is_some_and(|size| bytes.try_reserve_exact(size).is_ok());
    if !reserved {
        bail!(
            "not enough memory to load {} ({} MB)",
            path.display(),
            size / (1 << 20)
        );
    }
    file.read_to_end(&mut bytes)
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(bytes)
}

#[cfg(not(target_family = "wasm"))]
pub(crate) fn map_file(path: &Path) -> Result<FileBytes> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    // SAFETY: bundle writers replace files by renaming a complete temporary
    // file into place and never write to or truncate a published file, so
    // the mapped bytes do not change while mapped.
    unsafe { Mmap::map(&file) }.with_context(|| format!("memory-mapping {}", path.display()))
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

/// A structure the reader can rebuild from other sections. `Derived` is
/// written only when the writer checked that the rebuild is identical.
#[derive(Serialize, Deserialize)]
enum Stored<T> {
    Derived,
    Explicit(T),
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

/// Tag of an acceleration bundle whose three offset arrays are 64-bit.
const ACCELERATION_TAG_WIDE: &str = "acceleration";
/// Tag of an acceleration bundle with a width flag before its arrays:
/// offsets are 32-bit when the flag is set.
const ACCELERATION_TAG: &str = "acceleration_v2";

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
    encode_acceleration_as(writer, bundle, false)
}

/// Writes `bundle`; `legacy` selects the layout of [`ACCELERATION_TAG_WIDE`],
/// which only tests of old-bundle loading write.
fn encode_acceleration_as(
    writer: &mut SectionWriter,
    bundle: &DatasetAccelerationBundle,
    legacy: bool,
) -> Result<()> {
    let offsets = [
        &bundle.upward_first_out,
        &bundle.downward_first_in,
        &bundle.downward_first_out,
    ];
    let narrow = !legacy && offsets.iter().all(|offsets| offsets.is_narrow());
    writer.write_bincode(&if legacy {
        ACCELERATION_TAG_WIDE
    } else {
        ACCELERATION_TAG
    })?;
    writer.write_bincode(&AccelerationHeader {
        schema_version: bundle.schema_version,
        source_topology_bundle_id: bundle.source_topology_bundle_id.clone(),
        algorithm: bundle.algorithm.clone(),
        stats: bundle.stats.clone(),
        hierarchy_key: bundle.hierarchy_key,
    })?;
    if !legacy {
        writer.write_bincode(&narrow)?;
    }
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
    if tag != ACCELERATION_TAG && tag != ACCELERATION_TAG_WIDE {
        bail!("expected an acceleration bundle, found '{tag}'");
    }
    let header: AccelerationHeader = reader.read_bincode()?;
    if header.schema_version != ACCELERATION_BUNDLE_SCHEMA_VERSION {
        return Err(unsupported_format_error(path));
    }
    let narrow = tag == ACCELERATION_TAG && reader.read_bincode::<bool>()?;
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
// Per-edge metrics plus the customized CCH weight sets the compile produced
// (empty sets stay empty), keyed by the hierarchy they were customized on.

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
}

#[derive(Serialize, Deserialize)]
struct CompiledAccelerationHeader {
    schema_version: u32,
    source_acceleration_bundle_id: CacheBundleId,
    source_hierarchy_key: u64,
    algorithm: String,
}

#[derive(Serialize, Deserialize)]
struct CompiledCostComponentHeader {
    name: String,
    weight: f64,
    scales_with_travel_time: bool,
    overlay_name: Option<String>,
    invert_overlay: bool,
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
            }),
        temporal: CompiledTemporalProfile {
            rules: Default::default(),
            ..bundle.temporal.clone()
        },
        components: bundle
            .components
            .iter()
            .map(|component| CompiledCostComponentHeader {
                name: component.name.clone(),
                weight: component.weight,
                scales_with_travel_time: component.scales_with_travel_time,
                overlay_name: component.overlay_name.clone(),
                invert_overlay: component.invert_overlay,
            })
            .collect(),
    })?;
    // The edge-id column predates metrics being addressed by position; it
    // now holds the positions, which readers only use for its length.
    writer.write_u32s(&(0..bundle.edge_metrics.len() as u32).collect::<Vec<_>>())?;
    // Travel times and costs derive from a few speed classes and integer
    // lengths, so (time, cost) pairs repeat heavily.
    writer.write_interned(&bundle.edge_metrics)?;
    for component in &bundle.components {
        ensure_len(
            "compiled profile component",
            component.edge_values.len(),
            bundle.edge_metrics.len(),
        )?;
        writer.write_interned(&component.edge_values)?;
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
    Ok(())
}

/// `values` as a shared component column: a live column with the same bits
/// read earlier in this process (profiles on one dataset often repeat
/// components, and some components repeat within a profile), or a new one.
/// Entries are weak, so columns live only as long as their profiles.
fn shared_component_column(values: Vec<f32>) -> std::sync::Arc<[f32]> {
    use std::sync::{Arc, Mutex, PoisonError, Weak};
    static COLUMNS: Mutex<Vec<Weak<[f32]>>> = Mutex::new(Vec::new());
    let mut columns = COLUMNS.lock().unwrap_or_else(PoisonError::into_inner);
    columns.retain(|column| column.strong_count() > 0);
    let bits = bytemuck::cast_slice::<f32, u32>(&values);
    if let Some(column) = columns.iter().filter_map(Weak::upgrade).find(|column| {
        column.len() == values.len() && bytemuck::cast_slice::<f32, u32>(column) == bits
    }) {
        return column;
    }
    let column: Arc<[f32]> = values.into();
    columns.push(Arc::downgrade(&column));
    column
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

    let edge_count = reader.read_u32s()?.len();
    let edge_metrics: Vec<CompiledEdgeMetric> = reader.read_interned()?;
    ensure_len("compiled edge metrics", edge_metrics.len(), edge_count)?;

    let mut components = Vec::with_capacity(header.components.len());
    for component in header.components {
        let edge_values: Vec<f32> = reader.read_interned()?;
        ensure_len(
            "compiled profile component",
            edge_values.len(),
            edge_metrics.len(),
        )?;
        components.push(CompiledCostComponent {
            name: component.name,
            weight: component.weight,
            edge_values: shared_component_column(edge_values),
            scales_with_travel_time: component.scales_with_travel_time,
            overlay_name: component.overlay_name,
            invert_overlay: component.invert_overlay,
        });
    }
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
            })
        })
        .transpose()?;

    Ok(CompiledProfileBundle {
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
    })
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

fn derived_edge_component_ids(
    node_component_ids: &[u32],
    routing: &[RoutingEdge],
) -> Option<Vec<u32>> {
    routing
        .iter()
        .map(|edge| node_component_ids.get(edge.from.0 as usize).copied())
        .collect()
}

pub(crate) fn write_topology_sectioned(path: &Path, bundle: &TopologyBundle) -> Result<()> {
    let mut writer = SectionWriter::create(path)?;
    encode_topology(&mut writer, bundle)?;
    writer.finish()
}

/// Tag of a topology bundle that always stores its adjacency arrays.
const TOPOLOGY_TAG_STORED_TRANSITIONS: &str = "topology";
/// Tag of a topology bundle with a flag before its adjacency arrays: the
/// node adjacency and the edge-transition table are left out when the
/// reader can rebuild them from the edge endpoints.
const TOPOLOGY_TAG: &str = "topology_v2";
/// Tag of a topology bundle whose edges have interior geometry (junction
/// compaction): the layout of [`TOPOLOGY_TAG`] followed by the edge shape
/// columns. Readers that do not know the tag refuse the bundle, so none
/// draws such an edge as a straight line.
const TOPOLOGY_TAG_SHAPES: &str = "topology_v3";

/// The adjacency that [`EdgeBasedTopology::build`] gives for `routing`.
fn derived_edge_based_topology(node_count: usize, routing: &[RoutingEdge]) -> EdgeBasedTopology {
    EdgeBasedTopology::build(node_count, routing.len(), |edge| {
        (routing[edge].from.0, routing[edge].to.0)
    })
}

fn encode_topology(writer: &mut SectionWriter, bundle: &TopologyBundle) -> Result<()> {
    encode_topology_as(writer, bundle, false)
}

/// Writes `bundle`; `legacy` selects the layout of
/// [`TOPOLOGY_TAG_STORED_TRANSITIONS`], which only tests of old-bundle
/// loading write.
fn encode_topology_as(
    writer: &mut SectionWriter,
    bundle: &TopologyBundle,
    legacy: bool,
) -> Result<()> {
    let layers = &bundle.edge_layers;
    let edge_count = layers.routing.len();
    layers.validate().map_err(anyhow::Error::msg)?;
    let shapes = &layers.shapes;
    shapes.validate(edge_count).map_err(anyhow::Error::msg)?;
    writer.write_bincode(&if legacy {
        TOPOLOGY_TAG_STORED_TRANSITIONS
    } else if shapes.is_empty() {
        TOPOLOGY_TAG
    } else {
        TOPOLOGY_TAG_SHAPES
    })?;
    writer.write_bincode(&TopologyHeader {
        schema_version: bundle.schema_version,
        source_path: bundle.source_path.clone(),
        turn_restrictions: bundle.turn_restrictions.clone(),
        names: bundle.names.clone(),
        node_count: bundle.nodes.len() as u64,
        edge_count: edge_count as u64,
        admin_source: bundle.regions.admin_source.clone(),
        admin_areas: bundle.regions.admin_areas.clone(),
        timezones: bundle.regions.timezones.clone(),
        dem: bundle.elevation.dem.clone(),
    })?;

    // Nodes: coordinates are usually OSM decimicro degrees and elevation
    // absent; the codecs collapse both.
    let column = |f: fn(&TopologyNode) -> f64| bundle.nodes.iter().map(f).collect::<Vec<_>>();
    writer.write_f64s(&column(TopologyNode::lon))?;
    writer.write_f64s(&column(TopologyNode::lat))?;
    writer.write_f64s(&column(TopologyNode::z))?;
    let spatial_index = match &bundle.spatial_index {
        None => Some(None),
        Some(index) if NodeSpatialIndex::build(&bundle.nodes).as_ref() == Some(index) => None,
        Some(index) => Some(Some(index.clone())),
    };
    match spatial_index {
        None => writer.write_bincode(&Stored::<Option<NodeSpatialIndex>>::Derived)?,
        Some(index) => writer.write_bincode(&Stored::Explicit(index))?,
    }

    // Routing records, then the cold per-edge columns.
    let routing = &layers.routing;
    let u32s = |f: fn(&RoutingEdge) -> u32| routing.iter().map(f).collect::<Vec<_>>();
    writer.write_u32s(&u32s(|edge| edge.from.0))?;
    writer.write_u32s(&u32s(|edge| edge.to.0))?;
    writer.write_u32s(&u32s(|edge| edge.length_m))?;
    writer.write_u32s(&u32s(RoutingEdge::temporal_rule_raw))?;
    writer.write_u32s(&u32s(|edge| edge.flags))?;
    writer.write_i64s(&layers.source_way_ids)?;
    // Elevation columns that are empty in memory are zero everywhere.
    for values in [&layers.ascent_m, &layers.descent_m] {
        if values.is_empty() {
            writer.write_f32s(&vec![0.0; edge_count])?;
        } else {
            writer.write_f32s(values)?;
        }
    }
    writer.write_u32s(&layers.feature_rows)?;
    writer.write_i64s(
        &layers
            .source_directions
            .iter()
            .map(|direction| i64::from(*direction))
            .collect::<Vec<_>>(),
    )?;

    // Profile attribute rows are interned; names are a sentinel column.
    writer.write_bincode(&layers.profile_rows())?;
    writer.write_u32s(layers.profile_row_index())?;
    writer.write_u32s(&layers.name_indexes)?;
    // Physical vehicle restrictions are sparse: a small record table plus
    // edge-sorted rows, which delta-encode to about a byte each.
    let vehicle_restrictions = &layers.vehicle_restrictions;
    vehicle_restrictions
        .validate(edge_count)
        .map_err(anyhow::Error::msg)?;
    writer.write_bincode(&vehicle_restrictions.restrictions)?;
    writer.write_u32s(&vehicle_restrictions.edges)?;
    writer.write_u32s(&vehicle_restrictions.edge_restrictions)?;

    let ebt = &bundle.edge_based_topology;
    ensure_edge_based_topology(ebt, bundle.nodes.len(), edge_count)?;
    // The node adjacency lists each node's edges in index order, and every
    // edge continues into every edge that leaves its head node, so both
    // tables follow from the edge endpoints. They are left out when the
    // rebuild gives exactly the arrays in memory.
    let derived_transitions =
        !legacy && derived_edge_based_topology(bundle.nodes.len(), routing) == *ebt;
    if !legacy {
        if derived_transitions {
            writer.write_bincode(&Stored::<()>::Derived)?;
        } else {
            writer.write_bincode(&Stored::Explicit(()))?;
        }
    }
    if !derived_transitions {
        for column in [
            &ebt.node_first_out,
            &ebt.node_edge_order,
            &ebt.edge_transition_first_out,
            &ebt.edge_transition_edges,
        ] {
            writer.write_raw::<u32>(column)?;
        }
    }
    writer.write_u32s(&bundle.node_component_ids)?;
    if (bundle.edge_component_ids.is_empty() && edge_count != 0)
        || derived_edge_component_ids(&bundle.node_component_ids, routing).as_ref()
            == Some(&bundle.edge_component_ids)
    {
        writer.write_bincode(&Stored::<()>::Derived)?;
    } else {
        writer.write_bincode(&Stored::Explicit(()))?;
        writer.write_u32s(&bundle.edge_component_ids)?;
    }
    write_feature_attributes(writer, &bundle.feature_attributes)?;
    writer.write_bincode(&bundle.temporal_rule_sets)?;

    // Region and elevation columns are empty when the layer was not
    // imported; nodes in one area or zone collapse to a constant.
    let regions = &bundle.regions;
    let elevation = &bundle.elevation;
    for (name, len, expected) in [
        (
            "node admin areas",
            regions.node_admin_area.len(),
            bundle.nodes.len(),
        ),
        (
            "node timezones",
            regions.node_timezone.len(),
            bundle.nodes.len(),
        ),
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
    writer.write_u32s(&regions.node_admin_area)?;
    writer.write_u32s(&regions.node_timezone)?;
    let widen = |values: &[u16]| {
        values
            .iter()
            .map(|value| u32::from(*value))
            .collect::<Vec<_>>()
    };
    writer.write_u32s(&widen(&elevation.edge_max_uphill_permille))?;
    writer.write_u32s(&widen(&elevation.edge_max_downhill_permille))?;
    if !legacy && !shapes.is_empty() {
        // Points of one polyline are near each other, so the coordinate
        // columns delta-encode to a byte or two per value.
        let (edge_rows, first_point, lon_e7, lat_e7, share, z) = shapes.columns();
        let widen = |values: &[i32]| values.iter().map(|v| i64::from(*v)).collect::<Vec<_>>();
        writer.write_u32s(edge_rows)?;
        writer.write_u32s(first_point)?;
        writer.write_i64s(&widen(lon_e7))?;
        writer.write_i64s(&widen(lat_e7))?;
        writer.write_f32s(share)?;
        writer.write_f32s(z)?;
    }
    Ok(())
}

pub(crate) fn read_topology_sectioned(bytes: &BundleBytes, path: &Path) -> Result<TopologyBundle> {
    let mut reader = SectionReader::shared(bytes, path)?;
    let tag: String = reader.read_bincode()?;
    if tag != TOPOLOGY_TAG && tag != TOPOLOGY_TAG_STORED_TRANSITIONS && tag != TOPOLOGY_TAG_SHAPES {
        bail!("expected a topology bundle, found '{tag}'");
    }
    let flagged_transitions = tag != TOPOLOGY_TAG_STORED_TRANSITIONS;
    let has_shapes = tag == TOPOLOGY_TAG_SHAPES;
    let header: TopologyHeader = reader.read_bincode()?;
    if header.schema_version != TOPOLOGY_BUNDLE_SCHEMA_VERSION {
        return Err(unsupported_format_error(path));
    }
    let node_count = usize::try_from(header.node_count).context("node count overflow")?;
    let edge_count = usize::try_from(header.edge_count).context("edge count overflow")?;

    // Nodes, routing columns and the profile/name columns are
    // independent: decode the three groups concurrently. Each column is
    // decoded straight into its final array.
    let mut node_reader = reader.take(4)?;
    let mut routing_reader = reader.take(10)?;
    let mut layer_reader = reader.take(6)?;
    let (nodes, (routing, layers)) = rayon::join(
        move || -> Result<_> {
            let reader = &mut node_reader;
            let lons = reader.read_f64s()?;
            ensure_len("longitudes", lons.len(), node_count)?;
            let mut nodes: Vec<TopologyNode> = lons
                .into_iter()
                .map(|lon| TopologyNode::new(lon, 0.0, f64::NAN))
                .collect();
            let lats = reader.read_f64s()?;
            ensure_len("latitudes", lats.len(), node_count)?;
            for (node, lat) in nodes.iter_mut().zip(lats) {
                node.set_lat(lat);
            }
            let elevations = reader.read_f64s()?;
            ensure_len("elevations", elevations.len(), node_count)?;
            for (node, z) in nodes.iter_mut().zip(elevations) {
                node.set_z(z);
            }
            let spatial_index = match reader.read_bincode::<Stored<Option<NodeSpatialIndex>>>()? {
                Stored::Derived => Some(
                    NodeSpatialIndex::build(&nodes).context("derived spatial index needs nodes")?,
                ),
                Stored::Explicit(index) => index,
            };

            Ok((nodes, spatial_index))
        },
        move || {
            rayon::join(
                move || -> Result<_> {
                    let reader = &mut routing_reader;
                    let mut routing = vec![RoutingEdge::default(); edge_count];
                    let mut fill = |name: &str, set: fn(&mut RoutingEdge, u32)| -> Result<()> {
                        let values = reader.read_u32s()?;
                        ensure_len(name, values.len(), edge_count)?;
                        for (edge, value) in routing.iter_mut().zip(values) {
                            set(edge, value);
                        }
                        Ok(())
                    };
                    fill("edge tails", |edge, value| edge.from = NodeId(value))?;
                    fill("edge heads", |edge, value| edge.to = NodeId(value))?;
                    fill("lengths", |edge, value| edge.length_m = value)?;
                    fill("temporal rule ids", RoutingEdge::set_temporal_rule_raw)?;
                    fill("flags", |edge, value| edge.flags = value)?;
                    let source_way_ids = reader.read_i64s()?;
                    let ascent_m = reader.read_f32s()?;
                    let descent_m = reader.read_f32s()?;
                    let feature_rows = reader.read_u32s()?;
                    let source_directions =
                        codec::decode_i64s_as(&reader.next_section()?, |value| {
                            i8::try_from(value).context("source direction out of range")
                        })?;
                    for (name, len) in [
                        ("way ids", source_way_ids.len()),
                        ("ascents", ascent_m.len()),
                        ("descents", descent_m.len()),
                        ("feature rows", feature_rows.len()),
                        ("source directions", source_directions.len()),
                    ] {
                        ensure_len(name, len, edge_count)?;
                    }

                    Ok((
                        routing,
                        source_way_ids,
                        ascent_m,
                        descent_m,
                        feature_rows,
                        source_directions,
                    ))
                },
                move || -> Result<_> {
                    let reader = &mut layer_reader;
                    let profile_rows: Vec<EdgeProfileAttributes> = reader.read_bincode()?;
                    let profile_row_index = reader.read_u32s()?;
                    let name_indexes = reader.read_u32s()?;
                    ensure_len("edge profile rows", profile_row_index.len(), edge_count)?;
                    ensure_len("edge names", name_indexes.len(), edge_count)?;
                    let vehicle_restrictions = VehicleRestrictionTable {
                        restrictions: reader.read_bincode()?,
                        edges: reader.read_u32s()?,
                        edge_restrictions: reader.read_u32s()?,
                    };
                    vehicle_restrictions
                        .validate(edge_count)
                        .map_err(anyhow::Error::msg)?;

                    Ok((
                        profile_rows,
                        profile_row_index,
                        name_indexes,
                        vehicle_restrictions,
                    ))
                },
            )
        },
    );
    let (nodes, spatial_index) = nodes?;
    let (routing, source_way_ids, ascent_m, descent_m, feature_rows, source_directions) = routing?;
    let (profile_rows, profile_row_index, name_indexes, vehicle_restrictions) = layers?;
    let mut edge_layers = TopologyEdgeLayers::default();
    edge_layers.routing = routing;
    edge_layers.source_way_ids = source_way_ids;
    edge_layers.ascent_m = ascent_m;
    edge_layers.descent_m = descent_m;
    edge_layers.feature_rows = feature_rows;
    edge_layers.source_directions = source_directions;
    edge_layers.set_profile_columns(profile_rows, profile_row_index);
    edge_layers.name_indexes = name_indexes;
    edge_layers.vehicle_restrictions = vehicle_restrictions;
    edge_layers.validate().map_err(anyhow::Error::msg)?;
    edge_layers.elide_zero_elevation_columns();
    let routing = &edge_layers.routing;

    let stored_transitions = !flagged_transitions
        || matches!(reader.read_bincode::<Stored<()>>()?, Stored::Explicit(()));
    let edge_based_topology = if stored_transitions {
        EdgeBasedTopology {
            node_first_out: reader.read_raw()?,
            node_edge_order: reader.read_raw()?,
            edge_transition_first_out: reader.read_raw()?,
            edge_transition_edges: reader.read_raw()?,
        }
    } else {
        if routing
            .iter()
            .any(|edge| edge.from.0 as usize >= node_count || edge.to.0 as usize >= node_count)
        {
            bail!("topology edge references a missing node");
        }
        derived_edge_based_topology(node_count, routing)
    };
    ensure_edge_based_topology(&edge_based_topology, node_count, edge_count)?;
    let rest = (|| -> Result<_> {
        let node_component_ids = reader.read_u32s()?;
        let edge_component_ids = match reader.read_bincode::<Stored<()>>()? {
            // Left empty: an edge then has the component of its tail node.
            Stored::Derived => {
                if routing
                    .iter()
                    .any(|edge| edge.from.0 as usize >= node_component_ids.len())
                {
                    bail!("edge components reference missing nodes");
                }
                Vec::new()
            }
            Stored::Explicit(()) => reader.read_u32s()?,
        };
        let feature_attributes = read_feature_attributes(&mut reader)?;
        let temporal_rule_sets = reader.read_bincode()?;
        let node_admin_area = reader.read_u32s()?;
        let node_timezone = reader.read_u32s()?;
        let narrow = |values: Vec<u32>| -> Result<Vec<u16>> {
            values
                .into_iter()
                .map(|value| u16::try_from(value).context("edge grade out of range"))
                .collect()
        };
        let uphill = narrow(reader.read_u32s()?)?;
        let downhill = narrow(reader.read_u32s()?)?;
        for (name, len, expected) in [
            ("node admin areas", node_admin_area.len(), node_count),
            ("node timezones", node_timezone.len(), node_count),
            ("edge uphill grades", uphill.len(), edge_count),
            ("edge downhill grades", downhill.len(), edge_count),
        ] {
            if len != 0 {
                ensure_len(name, len, expected)?;
            }
        }
        let shapes = if has_shapes {
            let narrow = |values: Vec<i64>| -> Result<Vec<i32>> {
                values
                    .into_iter()
                    .map(|value| i32::try_from(value).context("edge shape coordinate out of range"))
                    .collect()
            };
            netweevil_core::EdgeShapes::from_columns(
                reader.read_u32s()?,
                reader.read_u32s()?,
                narrow(reader.read_i64s()?)?,
                narrow(reader.read_i64s()?)?,
                reader.read_f32s()?,
                reader.read_f32s()?,
                edge_count,
            )
            .map_err(anyhow::Error::msg)?
        } else {
            netweevil_core::EdgeShapes::default()
        };
        Ok((
            node_component_ids,
            edge_component_ids,
            feature_attributes,
            temporal_rule_sets,
            (node_admin_area, node_timezone, uphill, downhill),
            shapes,
        ))
    })();
    let (
        node_component_ids,
        edge_component_ids,
        feature_attributes,
        temporal_rule_sets,
        (node_admin_area, node_timezone, uphill, downhill),
        shapes,
    ) = rest?;
    edge_layers.shapes = shapes;

    Ok(TopologyBundle {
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
        regions: netweevil_core::TopologyRegions {
            admin_source: header.admin_source,
            admin_areas: header.admin_areas,
            node_admin_area,
            timezones: header.timezones,
            node_timezone,
        },
        elevation: netweevil_core::TopologyElevation {
            dem: header.dem,
            edge_max_uphill_permille: uphill,
            edge_max_downhill_permille: downhill,
        },
    })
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
