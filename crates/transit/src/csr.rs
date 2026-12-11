//! Lists of different lengths in one flat array.

use std::ops::Index;

/// `rows` lists of `T`, stored one after another. Takes 4 bytes for each list
/// beside the items, and allocates exactly.
#[derive(Debug, Clone)]
pub(crate) struct Csr<T> {
    /// Start of each row in `items`, and the end of the last one.
    first: Vec<u32>,
    items: Vec<T>,
}

impl<T: Copy + Default> Csr<T> {
    /// Groups `(row, item)` pairs by row. Items of a row keep their order.
    /// The pairs are read two times.
    pub(crate) fn group(rows: usize, pairs: impl Iterator<Item = (u32, T)> + Clone) -> Self {
        // `first[row + 1]` counts the row, then holds its start while the row
        // fills, and so ends as the start of the next one.
        let mut first = vec![0_u32; rows + 1];
        for (row, _) in pairs.clone() {
            first[row as usize + 1] += 1;
        }
        let mut start = 0_u32;
        for slot in &mut first[1..] {
            let count = std::mem::replace(slot, start);
            start = start
                .checked_add(count)
                .expect("a timetable has fewer than 2^32 connections and transfers");
        }
        let mut items = vec![T::default(); start as usize];
        for (row, item) in pairs {
            let slot = &mut first[row as usize + 1];
            items[*slot as usize] = item;
            *slot += 1;
        }
        Self { first, items }
    }
}

impl<T> Csr<T> {
    /// Joins parts that each hold some consecutive rows, as row lengths and
    /// items.
    pub(crate) fn join(parts: Vec<(Vec<u32>, Vec<T>)>) -> Self {
        let mut first =
            Vec::with_capacity(1 + parts.iter().map(|part| part.0.len()).sum::<usize>());
        let mut items = Vec::with_capacity(parts.iter().map(|part| part.1.len()).sum());
        first.push(0);
        let mut end = 0_u32;
        for (lengths, part) in parts {
            for length in lengths {
                end = end
                    .checked_add(length)
                    .expect("a timetable has fewer than 2^32 transfers");
                first.push(end);
            }
            items.extend(part);
        }
        Self { first, items }
    }

    pub(crate) fn len(&self) -> usize {
        self.first.len() - 1
    }

    /// Bytes of the arrays.
    pub(crate) fn bytes(&self) -> usize {
        self.first.len() * size_of::<u32>() + self.items.len() * size_of::<T>()
    }

    #[inline]
    pub(crate) fn get(&self, row: usize) -> Option<&[T]> {
        (row < self.len()).then(|| &self[row])
    }

    pub(crate) fn rows(&self) -> impl Iterator<Item = &[T]> {
        (0..self.len()).map(|row| &self[row])
    }

    /// All items with the row they are in.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (u32, u32, &T)> + Clone {
        (0..self.len()).flat_map(|row| {
            self[row]
                .iter()
                .enumerate()
                .map(move |(slot, item)| (row as u32, slot as u32, item))
        })
    }

    pub(crate) fn for_each_row_mut(&mut self, mut visit: impl FnMut(&mut [T])) {
        for row in 0..self.len() {
            visit(&mut self.items[self.first[row] as usize..self.first[row + 1] as usize]);
        }
    }
}

impl<T> Index<usize> for Csr<T> {
    type Output = [T];

    #[inline]
    fn index(&self, row: usize) -> &[T] {
        &self.items[self.first[row] as usize..self.first[row + 1] as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_keep_item_order_and_empty_rows() {
        let pairs = [(3, 'a'), (1, 'b'), (3, 'c'), (1, 'd'), (3, 'e')];
        let mut grouped = Csr::group(5, pairs.into_iter());
        let rows = grouped.rows().map(<[_]>::to_vec).collect::<Vec<_>>();
        let expected = [vec![], vec!['b', 'd'], vec![], vec!['a', 'c', 'e'], vec![]];
        assert_eq!(rows, expected);
        assert_eq!(grouped.get(4), Some([].as_slice()));
        assert_eq!(grouped.get(5), None);
        assert_eq!(grouped.entries().nth(1), Some((1, 1, &'d')));

        let joined = Csr::join(vec![
            (vec![0, 2], vec!['b', 'd']),
            (vec![], vec![]),
            (vec![0, 3, 0], vec!['a', 'c', 'e']),
        ]);
        assert!(joined.rows().eq(grouped.rows()));

        grouped.for_each_row_mut(<[_]>::reverse);
        assert_eq!(grouped[3], ['e', 'c', 'a']);
        assert_eq!(Csr::<u32>::group(0, std::iter::empty()).len(), 0);
    }
}
