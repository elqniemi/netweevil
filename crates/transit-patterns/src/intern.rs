//! Content interning over flat arenas: ids, names, service-day bitsets, stop
//! sequences and travel-time profiles of a feed are kept once each.

use std::hash::{BuildHasher, Hash};

use anyhow::{Context, Result};

use super::file::Strings;

pub(super) const NONE: u32 = u32::MAX;

/// Slices of `T` stored once each in one arena, numbered in order of first
/// appearance. Lookups go through an open-addressing table of entry numbers,
/// so an entry costs its values plus about 16 bytes.
pub(super) struct Interner<T> {
    values: Vec<T>,
    /// Arena end of each entry.
    ends: Vec<u64>,
    /// `entry + 1`, or 0 for a free slot. The length is a power of two.
    slots: Vec<u32>,
    hasher: std::hash::BuildHasherDefault<std::hash::DefaultHasher>,
}

impl<T> Default for Interner<T> {
    fn default() -> Self {
        Self {
            values: Vec::new(),
            ends: Vec::new(),
            slots: vec![0; 1024],
            hasher: Default::default(),
        }
    }
}

impl<T: Copy + Eq + Hash> Interner<T> {
    pub(super) fn len(&self) -> usize {
        self.ends.len()
    }

    pub(super) fn get(&self, entry: u32) -> &[T] {
        let entry = entry as usize;
        let start = entry.checked_sub(1).map_or(0, |last| self.ends[last]);
        &self.values[start as usize..self.ends[entry] as usize]
    }

    pub(super) fn values(&self) -> &[T] {
        &self.values
    }

    /// The slot that holds `values`, or the free slot where it belongs.
    fn slot(&self, values: &[T]) -> usize {
        let mask = self.slots.len() - 1;
        let mut slot = self.hasher.hash_one(values) as usize & mask;
        loop {
            match self.slots[slot] {
                0 => return slot,
                entry if self.get(entry - 1) == values => return slot,
                _ => slot = (slot + 1) & mask,
            }
        }
    }

    pub(super) fn find(&self, values: &[T]) -> Option<u32> {
        self.slots[self.slot(values)].checked_sub(1)
    }

    /// The entry of `values` and whether this call added it.
    pub(super) fn intern(&mut self, values: &[T]) -> Result<(u32, bool)> {
        let slot = self.slot(values);
        if let Some(entry) = self.slots[slot].checked_sub(1) {
            return Ok((entry, false));
        }
        let entry = u32::try_from(self.ends.len())
            .ok()
            .filter(|entry| *entry < NONE - 1)
            .context("the GTFS feed has too many distinct records")?;
        self.values.extend_from_slice(values);
        self.ends.push(self.values.len() as u64);
        self.slots[slot] = entry + 1;
        if self.ends.len() * 2 > self.slots.len() {
            self.grow();
        }
        Ok((entry, true))
    }

    fn grow(&mut self) {
        self.slots = vec![0; self.slots.len() * 2];
        for entry in 0..self.ends.len() as u32 {
            // Entries are distinct, so this finds a free slot.
            let slot = self.slot(self.get(entry));
            self.slots[slot] = entry + 1;
        }
    }
}

impl Interner<u8> {
    /// The entries as a string pool.
    pub(super) fn into_strings(self) -> Result<Strings> {
        Strings::from_parts(self.ends, self.values)
    }
}
