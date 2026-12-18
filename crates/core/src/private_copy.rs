//! Changed copies of shared arrays that cost only what they change.
//!
//! A [`Column`] read from a bundle file is a view of a memory map. A private
//! copy of it maps the same part of the file again, copy-on-write: the
//! kernel duplicates only the pages that are written, and the rest stays
//! shared with every other user of the file. Arrays that are not in a mapped
//! file are copied in full.

use std::ops::{Deref, DerefMut};

use bytemuck::Pod;

use crate::Column;

/// A read-only memory map that can map parts of its file again for private
/// changes.
#[cfg(not(target_family = "wasm"))]
pub struct MappedFile {
    map: memmap2::Mmap,
    file: std::fs::File,
}

#[cfg(not(target_family = "wasm"))]
impl MappedFile {
    /// Maps `file`.
    ///
    /// # Safety
    ///
    /// No process may write to or truncate the file while it is mapped, as
    /// for [`memmap2::Mmap::map`].
    pub unsafe fn map(file: std::fs::File) -> std::io::Result<Self> {
        // SAFETY: passed on to the caller.
        let map = unsafe { memmap2::Mmap::map(&file) }?;
        Ok(Self { map, file })
    }

    /// A private, writable map of the `bytes` of this file.
    fn private_part(&self, bytes: &[u8]) -> Option<memmap2::MmapMut> {
        let offset = (bytes.as_ptr() as usize).checked_sub(self.map.as_ptr() as usize)?;
        if bytes.is_empty() || offset + bytes.len() > self.map.len() {
            return None;
        }
        // SAFETY: the file does not change while mapped (see `map`), and
        // writes to a private map never reach it.
        unsafe {
            memmap2::MmapOptions::new()
                .offset(offset as u64)
                .len(bytes.len())
                .map_copy(&self.file)
        }
        .ok()
    }
}

#[cfg(not(target_family = "wasm"))]
impl Deref for MappedFile {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.map
    }
}

/// A private map of a part of a file, followed by memory of its own into
/// which the copy can grow ([`Column::private_copy_with_room`]).
#[cfg(unix)]
struct RoomyMap {
    map: memmap2::MmapMut,
    /// Where the values start; the file part begins at a page boundary.
    start: usize,
    /// Bytes in use from `start` on.
    len: usize,
}

#[cfg(unix)]
impl RoomyMap {
    /// Maps the `bytes` of `file` with room for `room` more bytes. `None`
    /// when they are not in the file or the system refuses.
    fn new(file: &MappedFile, bytes: &[u8], room: usize) -> Option<Self> {
        use std::os::fd::AsRawFd;

        let offset = (bytes.as_ptr() as usize).checked_sub(file.map.as_ptr() as usize)?;
        if bytes.is_empty() || offset + bytes.len() > file.map.len() {
            return None;
        }
        // SAFETY: a query without side effects.
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
        let start = offset % page;
        let mapped = start + bytes.len();
        let mut map = memmap2::MmapOptions::new()
            .len((mapped + room).next_multiple_of(page))
            .no_reserve_swap()
            .map_anon()
            .ok()?;
        // SAFETY: the new map replaces the first pages of `map`, which
        // nothing refers to yet, and `map` unmaps them when dropped. The
        // file does not change while mapped (see `MappedFile::map`), writes
        // to a private map never reach it, and all of `mapped` is inside
        // the file.
        let address = unsafe {
            libc::mmap(
                map.as_mut_ptr().cast(),
                mapped,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_FIXED,
                file.file.as_raw_fd(),
                libc::off_t::try_from(offset - start).ok()?,
            )
        };
        (address != libc::MAP_FAILED).then_some(Self {
            map,
            start,
            len: bytes.len(),
        })
    }

    fn bytes(&self) -> &[u8] {
        &self.map[self.start..self.start + self.len]
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.map[self.start..self.start + self.len]
    }

    /// Appends `bytes` if there is room.
    fn push(&mut self, bytes: &[u8]) -> bool {
        let end = self.start + self.len;
        let Some(room) = self.map.get_mut(end..end + bytes.len()) else {
            return false;
        };
        room.copy_from_slice(bytes);
        self.len += bytes.len();
        true
    }
}

/// A private, writable copy of a [`Column`] ([`Column::private_copy`]).
pub struct PrivateCopy<T: Pod>(Storage<T>);

enum Storage<T> {
    #[cfg(not(target_family = "wasm"))]
    Mapped(memmap2::MmapMut),
    #[cfg(unix)]
    Roomy(RoomyMap),
    Owned(Vec<T>),
}

impl<T: Pod> PrivateCopy<T> {
    /// Appends `values`. A copy that was not made with enough room moves to
    /// the heap.
    pub fn extend_from_slice(&mut self, values: &[T]) {
        if values.is_empty() {
            return;
        }
        #[cfg(unix)]
        if let Storage::Roomy(map) = &mut self.0
            && map.push(bytemuck::cast_slice(values))
        {
            return;
        }
        if !matches!(self.0, Storage::Owned(_)) {
            self.0 = Storage::Owned(self.to_vec());
        }
        if let Storage::Owned(owned) = &mut self.0 {
            owned.extend_from_slice(values);
        }
    }

    pub fn push(&mut self, value: T) {
        self.extend_from_slice(&[value]);
    }
}

impl<T: Pod + Send + Sync> PrivateCopy<T> {
    /// The changed values as a column whose clones share them.
    pub fn freeze(self) -> Column<T> {
        match self.0 {
            #[cfg(not(target_family = "wasm"))]
            Storage::Mapped(map) => {
                let owner = std::sync::Arc::new(map);
                let bytes: *const [u8] = &owner[..];
                // SAFETY: the bytes belong to the map that the column now
                // keeps alive, and nothing can write to them any more.
                unsafe { Column::from_shared(owner.clone(), &*bytes) }
                    .expect("the map is aligned like the column it copies")
            }
            #[cfg(unix)]
            Storage::Roomy(map) => {
                let owner = std::sync::Arc::new(map);
                let bytes: *const [u8] = owner.bytes();
                // SAFETY: as above.
                unsafe { Column::from_shared(owner.clone(), &*bytes) }
                    .expect("the map is aligned like the column it copies")
            }
            Storage::Owned(values) => Column::share(values),
        }
    }

    /// Whether only the changed pages take memory.
    pub fn is_mapped(&self) -> bool {
        !matches!(self.0, Storage::Owned(_))
    }
}

impl<T: Pod> Deref for PrivateCopy<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        match &self.0 {
            #[cfg(not(target_family = "wasm"))]
            Storage::Mapped(map) => bytemuck::cast_slice(map),
            #[cfg(unix)]
            Storage::Roomy(map) => bytemuck::cast_slice(map.bytes()),
            Storage::Owned(values) => values,
        }
    }
}

impl<T: Pod> DerefMut for PrivateCopy<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        match &mut self.0 {
            #[cfg(not(target_family = "wasm"))]
            Storage::Mapped(map) => bytemuck::cast_slice_mut(map),
            #[cfg(unix)]
            Storage::Roomy(map) => bytemuck::cast_slice_mut(map.bytes_mut()),
            Storage::Owned(values) => values,
        }
    }
}

impl<T: Pod> Column<T> {
    /// A writable copy that leaves this column as it is. For a column in a
    /// mapped file, it takes memory only for the pages that are changed.
    pub fn private_copy(&self) -> PrivateCopy<T> {
        #[cfg(not(target_family = "wasm"))]
        if let Some(file) = self.owner_as::<MappedFile>()
            && let Some(map) = file.private_part(bytemuck::cast_slice(self.as_slice()))
        {
            return PrivateCopy(Storage::Mapped(map));
        }
        PrivateCopy(Storage::Owned(self.as_slice().to_vec()))
    }

    /// Like [`Self::private_copy`], for a copy that will get up to `room`
    /// more values. Unused room takes address space only.
    pub fn private_copy_with_room(&self, room: usize) -> PrivateCopy<T> {
        #[cfg(unix)]
        if let Some(file) = self.owner_as::<MappedFile>()
            && let Some(map) = RoomyMap::new(
                file,
                bytemuck::cast_slice(self.as_slice()),
                room * size_of::<T>(),
            )
        {
            return PrivateCopy(Storage::Roomy(map));
        }
        let mut values = Vec::with_capacity(self.len() + room);
        values.extend_from_slice(self.as_slice());
        PrivateCopy(Storage::Owned(values))
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::io::Write;
    use std::sync::Arc;

    use super::*;

    #[test]
    fn a_private_copy_of_a_mapped_column_leaves_the_file_alone() {
        let path = std::env::temp_dir().join(format!("netweevil-private-{}", std::process::id()));
        let values = (0..10_000_u32).collect::<Vec<_>>();
        std::fs::File::create(&path)
            .and_then(|mut file| file.write_all(bytemuck::cast_slice(&values)))
            .unwrap();
        // SAFETY: nothing else writes to the file.
        let file =
            Arc::new(unsafe { MappedFile::map(std::fs::File::open(&path).unwrap()) }.unwrap());
        // A view that does not start at a page boundary.
        let bytes: *const [u8] = &file[400..];
        // SAFETY: the bytes live as long as the map.
        let column = unsafe { Column::<u32>::from_shared(file.clone(), &*bytes) }.unwrap();
        let mut copy = column.private_copy();
        assert!(copy.is_mapped());
        copy[7] = 1;
        let changed = copy.freeze();
        assert_eq!((column[7], changed[7], changed[8]), (107, 1, 108));
        assert_eq!(changed.len(), column.len());
        assert_eq!(std::fs::read(&path).unwrap()[..], file[..]);
        // A copy that grows, first into its room and then past it.
        // Only Unix maps a copy with room; elsewhere it is on the heap.
        let mut grown = column.private_copy_with_room(1000);
        assert_eq!(grown.is_mapped(), cfg!(unix));
        let more = (0..9000_u32).collect::<Vec<_>>();
        grown.extend_from_slice(&more[..1000]);
        assert_eq!(grown.is_mapped(), cfg!(unix));
        grown[3] = 5;
        grown.extend_from_slice(&more[1000..]);
        let grown = grown.freeze();
        assert_eq!((grown[3], grown[4], column[3]), (5, 104, 103));
        assert_eq!(grown[column.len()..], more[..]);
        // A copy of the copy has no file behind it, and still works.
        let mut again = changed.private_copy();
        assert!(!again.is_mapped());
        again[8] = 2;
        assert_eq!((changed[8], again.freeze()[8]), (108, 2));
        std::fs::remove_file(path).unwrap();
    }
}
