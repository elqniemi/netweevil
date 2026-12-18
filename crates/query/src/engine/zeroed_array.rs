//! Per-state search arrays whose empty value is all zero bytes.
//!
//! The arrays come from zeroed allocations, which the OS backs with shared
//! zero pages until they are written, so a search that labels `k` states
//! commits memory for about `k` entries however many states the graph has.
//! Searches record the entries they write in a touched list and clear
//! exactly those afterwards; a search that touched a large share of the
//! array releases it instead, so a pooled scratch keeps no high-water pages.
//!
//! An array of a large network ([`sparse_labels`]) is held in pages of its
//! own instead: a directory with one word per page, and pages allocated when
//! a search first writes to them. It reserves no address space for the
//! states it never labels, and it frees its pages once it holds more than
//! [`RETAINED_PAGE_BYTES`]. Reads, writes and resets give the same values in
//! both forms.

use bytemuck::Zeroable;

use super::search_memory::sparse_labels;

/// A scratch array is released rather than cleared entry by entry once a
/// search touched more than `1 / RELEASE_DIVISOR` of its entries.
const RELEASE_DIVISOR: usize = 8;

/// Whether a scratch array of `len` entries with `touched` written entries
/// is released instead of cleared through its touched list.
pub(crate) fn release_after(len: usize, touched: usize) -> bool {
    touched > len / RELEASE_DIVISOR
}

/// Bit pattern of `+inf`; costs are stored XORed with it, so zero bits
/// decode to `+inf` and every other value round-trips exactly.
const INFINITY_BITS: u64 = f64::INFINITY.to_bits();

/// Encodes a cost so that `+inf` is all zero bits.
#[inline]
pub(crate) fn encode_cost(cost: f64) -> u64 {
    cost.to_bits() ^ INFINITY_BITS
}

/// Inverse of [`encode_cost`].
#[inline]
pub(crate) fn decode_cost(raw: u64) -> f64 {
    f64::from_bits(raw ^ INFINITY_BITS)
}

/// Encodes a state or arc link so that `u32::MAX` (no link) is zero.
#[inline]
pub(crate) fn encode_link(link: u32) -> u32 {
    link.wrapping_add(1)
}

/// Inverse of [`encode_link`].
#[inline]
pub(crate) fn decode_link(raw: u32) -> u32 {
    raw.wrapping_sub(1)
}

/// Bytes of one page of a paged array, as near as the entry size allows.
const PAGE_BYTES: usize = 4096;

/// Bytes of pages a paged array keeps between searches. An array that holds
/// more frees all of them at its next reset.
pub(crate) const RETAINED_PAGE_BYTES: usize = 8 << 20;

/// The entries of a large array in pages that are allocated when first
/// written. Entries of pages that were never written read as zero.
#[derive(Clone)]
struct PagedArray<T> {
    len: usize,
    /// For every page of the array, one more than its position in `pages`,
    /// or zero while it is not allocated. The directory comes from a zeroed
    /// allocation, so the system commits only the parts that searches use.
    directory: Box<[u32]>,
    pages: Vec<Box<[T]>>,
    /// Page number of each of `pages`.
    page_numbers: Vec<u32>,
    /// What an entry of a page that is not allocated reads as.
    zero: T,
}

impl<T: Zeroable + Copy> PagedArray<T> {
    /// Binary logarithm of the entries of one page.
    const SHIFT: u32 = {
        let size = std::mem::size_of::<T>();
        let entries = if size == 0 || size > PAGE_BYTES {
            1
        } else {
            PAGE_BYTES / size
        };
        entries.ilog2()
    };
    const MASK: usize = (1 << Self::SHIFT) - 1;

    fn new(len: usize) -> Self {
        let page_count = len.div_ceil(1 << Self::SHIFT);
        assert!(
            page_count < u32::MAX as usize,
            "a paged array numbers its pages in 32 bits"
        );
        Self {
            len,
            directory: bytemuck::zeroed_slice_box(page_count),
            pages: Vec::new(),
            page_numbers: Vec::new(),
            zero: T::zeroed(),
        }
    }

    #[inline(always)]
    fn entry(&self, index: usize) -> &T {
        assert!(index < self.len, "index out of bounds of a paged array");
        match self.directory[index >> Self::SHIFT] {
            0 => &self.zero,
            slot => &self.pages[slot as usize - 1][index & Self::MASK],
        }
    }

    #[inline(always)]
    fn get_mut(&mut self, index: usize) -> &mut T {
        assert!(index < self.len, "index out of bounds of a paged array");
        let page = index >> Self::SHIFT;
        let mut slot = self.directory[page];
        if slot == 0 {
            slot = self.allocate(page);
        }
        &mut self.pages[slot as usize - 1][index & Self::MASK]
    }

    /// Allocates the zeroed page `page` and returns its directory word.
    #[cold]
    fn allocate(&mut self, page: usize) -> u32 {
        self.pages
            .push(bytemuck::zeroed_slice_box(1 << Self::SHIFT));
        self.page_numbers.push(page as u32);
        let slot = u32::try_from(self.pages.len()).expect("fewer pages than the directory numbers");
        self.directory[page] = slot;
        slot
    }

    /// Bytes of the allocated pages.
    fn page_bytes(&self) -> usize {
        self.pages.len() * (std::mem::size_of::<T>() << Self::SHIFT)
    }

    /// Leaves `len` entries, all zero; see [`ZeroedArray::reset`].
    fn reset(&mut self, len: usize, touched: &[u32], release: bool) {
        if self.len != len {
            *self = Self::new(len);
            return;
        }
        if release || self.page_bytes() > RETAINED_PAGE_BYTES {
            for &page in &self.page_numbers {
                self.directory[page as usize] = 0;
            }
            self.pages = Vec::new();
            self.page_numbers = Vec::new();
            return;
        }
        for &index in touched {
            let index = index as usize;
            // An entry of a page that is not allocated is zero already.
            if let Some(&slot) = self.directory.get(index >> Self::SHIFT)
                && slot != 0
            {
                self.pages[slot as usize - 1][index & Self::MASK] = T::zeroed();
            }
        }
    }
}

/// A zero-allocated array of `T` whose all-zero value means "empty".
#[derive(Clone)]
pub(crate) struct ZeroedArray<T> {
    /// The entries of a dense array; empty while the array is paged. An
    /// access checks its index against this length either way, so the dense
    /// form pays nothing for the paged one.
    values: Box<[T]>,
    /// The entries of a paged array.
    paged: Option<Box<PagedArray<T>>>,
}

impl<T: Zeroable + Copy> Default for ZeroedArray<T> {
    fn default() -> Self {
        Self {
            values: Box::default(),
            paged: None,
        }
    }
}

impl<T: Zeroable + Copy> ZeroedArray<T> {
    /// `len` zero entries, in pages when `paged`.
    fn zeroed_as(len: usize, paged: bool) -> Self {
        if paged {
            Self {
                values: Box::default(),
                paged: Some(Box::new(PagedArray::new(len))),
            }
        } else {
            Self {
                values: bytemuck::zeroed_slice_box(len),
                paged: None,
            }
        }
    }

    pub(crate) fn len(&self) -> usize {
        match &self.paged {
            Some(paged) => paged.len,
            None => self.values.len(),
        }
    }

    #[inline]
    pub(crate) fn get(&self, index: usize) -> T {
        // Through a reference in both forms, so that a caller that reads one
        // field of a wide entry loads that field and copies nothing.
        let entry = match self.values.get(index) {
            Some(value) => value,
            None => self.paged_entry(index),
        };
        *entry
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, index: usize) -> &mut T {
        if index < self.values.len() {
            return &mut self.values[index];
        }
        self.get_mut_paged(index)
    }

    /// The entry of an index outside the dense entries. Out of line and
    /// cold, so that a caller holds only the dense access and a branch, as
    /// it did when an index out of bounds could only panic.
    #[cold]
    #[inline(never)]
    fn paged_entry(&self, index: usize) -> &T {
        match &self.paged {
            Some(paged) => paged.entry(index),
            None => out_of_bounds(index),
        }
    }

    /// [`Self::get_mut`] of an index outside the dense entries; see
    /// [`Self::paged_entry`].
    #[cold]
    #[inline(never)]
    fn get_mut_paged(&mut self, index: usize) -> &mut T {
        match &mut self.paged {
            Some(paged) => paged.get_mut(index),
            None => out_of_bounds(index),
        }
    }

    /// Leaves at least `len` entries, all zero. Entries outside `touched`
    /// must already be zero. With `release` (or when the array is too short)
    /// the buffer is dropped and a fresh zeroed one allocated; otherwise the
    /// `touched` entries are cleared in place. A paged array frees its pages
    /// instead, also when it holds more than [`RETAINED_PAGE_BYTES`].
    pub(crate) fn reset(&mut self, len: usize, touched: &[u32], release: bool) {
        self.reset_as(len, touched, release, sparse_labels(len));
    }

    /// [`Self::reset`] to the dense or the paged form.
    fn reset_as(&mut self, len: usize, touched: &[u32], release: bool, paged: bool) {
        if paged {
            self.values = Box::default();
            match &mut self.paged {
                Some(paged) => paged.reset(len, touched, release),
                None => self.paged = Some(Box::new(PagedArray::new(len))),
            }
            return;
        }
        if self.paged.take().is_some() || release || self.values.len() < len {
            self.values = Box::default();
            self.values = bytemuck::zeroed_slice_box(len);
            return;
        }
        for &index in touched {
            self.values[index as usize] = T::zeroed();
        }
    }

    /// A copy holding the `touched` entries (all others are zero). A
    /// densely touched array is moved out instead and this one left empty,
    /// so the next [`Self::reset`] allocates fresh pages.
    pub(crate) fn take_snapshot(&mut self, touched: &[u32]) -> Self {
        if release_after(self.len(), touched.len()) {
            return std::mem::take(self);
        }
        let mut copy = Self::zeroed_as(self.len(), self.paged.is_some());
        for &index in touched {
            *copy.get_mut(index as usize) = self.get(index as usize);
        }
        copy
    }

    /// Whether the entries are held in pages.
    #[cfg(test)]
    pub(crate) fn is_paged(&self) -> bool {
        self.paged.is_some()
    }

    /// Bytes of the pages a paged array holds; zero for a dense one.
    #[cfg(test)]
    pub(crate) fn page_bytes(&self) -> usize {
        self.paged.as_ref().map_or(0, |paged| paged.page_bytes())
    }

    /// Number of non-zero entries; for tests.
    #[cfg(test)]
    pub(crate) fn count_nonzero(&self) -> usize
    where
        T: bytemuck::Pod,
    {
        let pages = self.paged.iter().flat_map(|paged| paged.pages.iter());
        std::iter::once(&self.values)
            .chain(pages)
            .flat_map(|values| values.iter())
            .filter(|value| bytemuck::bytes_of(*value).iter().any(|&byte| byte != 0))
            .count()
    }
}

#[cold]
#[inline(never)]
fn out_of_bounds(index: usize) -> ! {
    panic!("index {index} is out of bounds of a search array")
}

/// Per-state costs with `+inf` (unreached) stored as zero.
#[derive(Clone, Default)]
pub(crate) struct CostArray(ZeroedArray<u64>);

impl CostArray {
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub(crate) fn get(&self, index: usize) -> f64 {
        decode_cost(self.0.get(index))
    }

    /// Whether `index` holds `+inf`.
    #[inline]
    pub(crate) fn is_unreached(&self, index: usize) -> bool {
        self.0.get(index) == 0
    }

    #[inline]
    pub(crate) fn set(&mut self, index: usize, cost: f64) {
        *self.0.get_mut(index) = encode_cost(cost);
    }

    pub(crate) fn reset(&mut self, len: usize, touched: &[u32], release: bool) {
        self.0.reset(len, touched, release);
    }

    pub(crate) fn take_snapshot(&mut self, touched: &[u32]) -> Self {
        Self(self.0.take_snapshot(touched))
    }

    #[cfg(test)]
    pub(crate) fn count_reached(&self) -> usize {
        self.0.count_nonzero()
    }

    #[cfg(test)]
    pub(crate) fn is_paged(&self) -> bool {
        self.0.is_paged()
    }
}

/// Per-state links with `u32::MAX` (no link) stored as zero.
#[derive(Clone, Default)]
pub(crate) struct LinkArray(ZeroedArray<u32>);

impl LinkArray {
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub(crate) fn get(&self, index: usize) -> u32 {
        decode_link(self.0.get(index))
    }

    #[inline]
    pub(crate) fn set(&mut self, index: usize, link: u32) {
        *self.0.get_mut(index) = encode_link(link);
    }

    pub(crate) fn reset(&mut self, len: usize, touched: &[u32], release: bool) {
        self.0.reset(len, touched, release);
    }

    pub(crate) fn take_snapshot(&mut self, touched: &[u32]) -> Self {
        Self(self.0.take_snapshot(touched))
    }

    #[cfg(test)]
    pub(crate) fn count_linked(&self) -> usize {
        self.0.count_nonzero()
    }
}

/// Clears a touched list, dropping its buffer after a large search so the
/// pooled scratch does not keep its high-water capacity.
pub(crate) fn reset_touched(touched: &mut Vec<u32>, release: bool) {
    if release {
        *touched = Vec::new();
    } else {
        touched.clear();
    }
}

/// One search direction's per-state costs and links with the touched list
/// that resets them.
#[derive(Default)]
pub(crate) struct SearchLabels {
    pub(crate) cost: CostArray,
    pub(crate) link: LinkArray,
    pub(crate) touched: Vec<u32>,
}

impl SearchLabels {
    /// Leaves at least `len` unreached states.
    pub(crate) fn prepare(&mut self, len: usize) {
        let release = release_after(self.cost.len(), self.touched.len());
        self.cost.reset(len, &self.touched, release);
        self.link.reset(len, &self.touched, release);
        reset_touched(&mut self.touched, release);
    }

    /// Lowers the cost of `index` to a finite `cost` that beats the known
    /// one by more than `f64::EPSILON`, recording `link`.
    #[inline]
    pub(crate) fn update(&mut self, index: usize, cost: f64, link: u32) -> bool {
        if !cost.is_finite() || cost + f64::EPSILON >= self.cost.get(index) {
            return false;
        }
        if self.cost.is_unreached(index) {
            self.touched.push(index as u32);
        }
        self.cost.set(index, cost);
        self.link.set(index, link);
        true
    }

    /// A copy of the labels without the touched list; see
    /// [`ZeroedArray::take_snapshot`].
    pub(crate) fn take_snapshot(&mut self) -> (CostArray, LinkArray) {
        (
            self.cost.take_snapshot(&self.touched),
            self.link.take_snapshot(&self.touched),
        )
    }
}

#[cfg(test)]
mod tests;
