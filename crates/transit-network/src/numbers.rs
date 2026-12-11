//! Numbers of joined feeds: the items of all bases one feed after another,
//! then the items the overlays add.
//!
//! Base numbers do not depend on the overlays, so links between feeds stay
//! valid when live data or edits change.

/// The numbers of one kind of item of one feed.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ItemNumbers {
    size: u32,
    base: u32,
    /// What to add to the number of an added item; it can wrap.
    added: u32,
}

impl ItemNumbers {
    #[inline]
    pub(crate) fn global(&self, local: u32) -> u32 {
        local.wrapping_add(if local < self.size {
            self.base
        } else {
            self.added
        })
    }
}

/// The numbers of one kind of item.
#[derive(Debug, Clone, Default)]
pub(crate) struct Numbering {
    /// First number of each feed, and the end.
    base: Vec<u32>,
    added: Vec<u32>,
}

impl Numbering {
    /// `(items of the base, items of the overlay)` for each feed. `None` when
    /// the numbers do not fit.
    pub(crate) fn new(sizes: impl Iterator<Item = (u32, u32)> + Clone) -> Option<Self> {
        let prefix = |start: u32, sizes: &mut dyn Iterator<Item = u32>| {
            let mut starts = vec![start];
            let mut end = start;
            for size in sizes {
                end = end.checked_add(size)?;
                starts.push(end);
            }
            // The highest number stands for "none".
            (end < u32::MAX).then_some(starts)
        };
        let base = prefix(0, &mut sizes.clone().map(|size| size.0))?;
        let added = prefix(*base.last()?, &mut sizes.map(|size| size.1))?;
        Some(Self { base, added })
    }

    pub(crate) fn len(&self) -> u32 {
        self.added.last().copied().unwrap_or_default()
    }

    pub(crate) fn base_len(&self) -> u32 {
        self.base.last().copied().unwrap_or_default()
    }

    /// Number of the first base item of a feed.
    pub(crate) fn first(&self, feed: usize) -> u32 {
        self.base[feed]
    }

    pub(crate) fn of_feed(&self, feed: usize) -> ItemNumbers {
        let size = self.base[feed + 1] - self.base[feed];
        ItemNumbers {
            size,
            base: self.base[feed],
            added: self.added[feed].wrapping_sub(size),
        }
    }

    #[inline]
    pub(crate) fn global(&self, feed: usize, local: u32) -> u32 {
        let start = self.base[feed];
        let size = self.base[feed + 1] - start;
        match local.checked_sub(size) {
            None => start + local,
            Some(added) => self.added[feed] + added,
        }
    }

    /// For an item of a feed: whether the overlay added it, and its position
    /// among the items of the base or the added ones.
    #[inline]
    pub(crate) fn row(&self, feed: usize, global: u32) -> (bool, u32) {
        if global < self.base_len() {
            (false, global - self.base[feed])
        } else {
            (true, global - self.added[feed])
        }
    }

    /// The feed of an item and its number in that feed.
    #[inline]
    pub(crate) fn local(&self, global: u32) -> (usize, u32) {
        // Most requests with live data have one feed.
        if let &[_, end] = self.base.as_slice() {
            return (
                0,
                if global < end {
                    global
                } else {
                    global - self.added[0] + end
                },
            );
        }
        if global < self.base_len() {
            let feed = self.base.partition_point(|start| *start <= global) - 1;
            (feed, global - self.base[feed])
        } else {
            let feed = self.added.partition_point(|start| *start <= global) - 1;
            let size = self.base[feed + 1] - self.base[feed];
            (feed, size + global - self.added[feed])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Numbering;

    #[test]
    fn numbers_go_both_ways_and_added_items_come_last() {
        let numbers = Numbering::new([(3, 1), (0, 2), (2, 0)].into_iter()).unwrap();
        assert_eq!(numbers.base_len(), 5);
        assert_eq!(numbers.len(), 8);
        let items = [
            (0, 0),
            (0, 1),
            (0, 2),
            (2, 0),
            (2, 1),
            (0, 3),
            (1, 0),
            (1, 1),
        ];
        for (global, (feed, local)) in items.into_iter().enumerate() {
            assert_eq!(numbers.local(global as u32), (feed, local));
            assert_eq!(numbers.global(feed, local), global as u32);
            assert_eq!(numbers.of_feed(feed).global(local), global as u32);
        }
        assert!(Numbering::new([(u32::MAX, 0)].into_iter()).is_none());
    }
}
