//! Compressed sparse rows of `f32` values, deterministic parallel helpers
//! and the seeded generator of the randomized searches.

use rayon::prelude::*;

/// Marks "no facility" and "no candidate".
pub(crate) const NONE: u32 = u32::MAX;

const ROW_CHUNK: usize = 2048;
const SUM_CHUNK: usize = 8192;

#[derive(Debug, Clone, Default)]
pub(crate) struct Csr {
    pub off: Vec<usize>,
    pub idx: Vec<u32>,
    pub val: Vec<f32>,
}

impl Csr {
    pub fn rows(&self) -> usize {
        self.off.len().saturating_sub(1)
    }

    pub fn nnz(&self) -> usize {
        self.idx.len()
    }

    #[inline]
    pub fn row(&self, row: usize) -> (&[u32], &[f32]) {
        let range = self.off[row]..self.off[row + 1];
        (&self.idx[range.clone()], &self.val[range])
    }

    #[inline]
    pub fn iter(&self, row: usize) -> impl Iterator<Item = (u32, f32)> + '_ {
        let (idx, val) = self.row(row);
        idx.iter().copied().zip(val.iter().copied())
    }

    /// Value at `(row, col)`; rows must be sorted by column.
    pub fn get(&self, row: usize, col: u32) -> Option<f32> {
        let (idx, val) = self.row(row);
        idx.binary_search(&col).ok().map(|at| val[at])
    }

    /// Rows built in parallel; `fill` appends the `(column, value)` entries
    /// of one row.
    pub fn build(rows: usize, fill: impl Fn(usize, &mut Vec<(u32, f32)>) + Sync) -> Self {
        let chunks: Vec<(Vec<usize>, Vec<u32>, Vec<f32>)> = (0..rows.div_ceil(ROW_CHUNK))
            .into_par_iter()
            .map(|chunk| {
                let mut lens = Vec::new();
                let mut idx = Vec::new();
                let mut val = Vec::new();
                let mut entries = Vec::new();
                for row in chunk * ROW_CHUNK..((chunk + 1) * ROW_CHUNK).min(rows) {
                    entries.clear();
                    fill(row, &mut entries);
                    lens.push(entries.len());
                    idx.extend(entries.iter().map(|entry| entry.0));
                    val.extend(entries.iter().map(|entry| entry.1));
                }
                (lens, idx, val)
            })
            .collect();
        let nnz = chunks.iter().map(|chunk| chunk.1.len()).sum();
        let mut out = Self {
            off: Vec::with_capacity(rows + 1),
            idx: Vec::with_capacity(nnz),
            val: Vec::with_capacity(nnz),
        };
        out.off.push(0);
        for (lens, idx, val) in chunks {
            for len in lens {
                out.off.push(out.off.last().unwrap() + len);
            }
            out.idx.extend(idx);
            out.val.extend(val);
        }
        out
    }

    /// Appends the rows of `other`.
    pub fn append(&mut self, other: &Csr) {
        let base = self.idx.len();
        if self.off.is_empty() {
            self.off.push(0);
        }
        self.off.extend(other.off[1..].iter().map(|off| off + base));
        self.idx.extend_from_slice(&other.idx);
        self.val.extend_from_slice(&other.val);
    }

    /// The same entries grouped by column; entries of a column keep
    /// ascending row order.
    pub fn transpose(&self, cols: usize) -> Self {
        let mut off = vec![0usize; cols + 1];
        for &col in &self.idx {
            off[col as usize + 1] += 1;
        }
        for col in 0..cols {
            off[col + 1] += off[col];
        }
        let mut next = off.clone();
        let mut idx = vec![0u32; self.idx.len()];
        let mut val = vec![0f32; self.idx.len()];
        for row in 0..self.rows() {
            for at in self.off[row]..self.off[row + 1] {
                let slot = &mut next[self.idx[at] as usize];
                idx[*slot] = row as u32;
                val[*slot] = self.val[at];
                *slot += 1;
            }
        }
        Self { off, idx, val }
    }
}

/// Sum of `term(0..n)` in a fixed chunk order, so the rounding does not
/// depend on the thread count.
pub(crate) fn par_sum(n: usize, term: impl Fn(usize) -> f64 + Sync) -> f64 {
    if n <= SUM_CHUNK {
        return (0..n).map(term).sum();
    }
    let parts: Vec<f64> = (0..n.div_ceil(SUM_CHUNK))
        .into_par_iter()
        .map(|chunk| {
            (chunk * SUM_CHUNK..((chunk + 1) * SUM_CHUNK).min(n))
                .map(&term)
                .sum()
        })
        .collect();
    parts.iter().sum()
}

/// SplitMix64.
#[derive(Debug, Clone)]
pub(crate) struct Rng(u64);

impl Rng {
    pub fn new(seed: u64, stream: u64) -> Self {
        let mut rng = Self(seed ^ stream.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        rng.next();
        rng
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n`; `n` must be positive.
    pub fn below(&mut self, n: usize) -> usize {
        (((self.next() >> 11) as u128 * n as u128) >> 53) as usize
    }
}

/// `f64` with a total order, for heaps and sorts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Total(pub f64);

impl Eq for Total {}

impl PartialOrd for Total {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Total {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}
