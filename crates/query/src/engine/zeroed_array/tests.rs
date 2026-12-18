use super::*;
use crate::engine::search_memory::{SPARSE_SEARCH_STATES, SearchMemory, with_search_memory};

/// An entry as wide as the widest search label.
type WideEntry = [u64; 7];

/// Entries of one page of a paged array of `T`.
fn page_entries<T: Zeroable + Copy>() -> usize {
    1 << PagedArray::<T>::SHIFT
}

/// Applies the same random writes, snapshots and resets to a dense and a
/// paged array and compares every read.
fn paged_matches_dense<T>(len: usize, value: impl Fn(u64) -> T)
where
    T: bytemuck::Pod + PartialEq + std::fmt::Debug,
{
    let mut random = 0x5eed_u64;
    let mut next = || {
        random = random
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        random >> 24
    };
    let mut dense = ZeroedArray::<T>::zeroed_as(len, false);
    let mut paged = ZeroedArray::<T>::zeroed_as(len, true);
    assert!(paged.is_paged() && !dense.is_paged());
    assert_eq!((dense.len(), paged.len()), (len, len));
    for round in 0..8 {
        let mut touched = Vec::new();
        // Later rounds write more entries than a snapshot copies.
        let writes = if round < 6 { 150 } else { len / 4 };
        for _ in 0..writes {
            let index = (next() % len as u64) as usize;
            let entry = value(next() | 1);
            *dense.get_mut(index) = entry;
            *paged.get_mut(index) = entry;
            touched.push(index as u32);
        }
        touched.sort_unstable();
        touched.dedup();
        for index in 0..len {
            assert_eq!(paged.get(index), dense.get(index));
        }
        assert_eq!(paged.count_nonzero(), touched.len());
        assert_eq!(dense.count_nonzero(), touched.len());

        let moved = release_after(len, touched.len());
        let dense_copy = dense.take_snapshot(&touched);
        let paged_copy = paged.take_snapshot(&touched);
        assert!(paged_copy.is_paged() && !dense_copy.is_paged());
        assert_eq!(paged.len(), if moved { 0 } else { len });
        assert_eq!(dense.len(), paged.len());
        for index in 0..len {
            assert_eq!(paged_copy.get(index), dense_copy.get(index));
        }

        dense.reset_as(len, &touched, moved, false);
        paged.reset_as(len, &touched, moved, true);
        assert_eq!((dense.len(), paged.len()), (len, len));
        assert_eq!((dense.count_nonzero(), paged.count_nonzero()), (0, 0));
    }
}

#[test]
fn paged_arrays_read_write_snapshot_and_reset_like_dense_ones() {
    paged_matches_dense::<u32>(5_000, |random| random as u32);
    paged_matches_dense::<u64>(3 * page_entries::<u64>() + 17, |random| random);
    paged_matches_dense::<WideEntry>(2_000, |random| [random, 0, random >> 3, 1, 0, random, 7]);
    // Fewer entries than one page.
    paged_matches_dense::<u64>(9, |random| random);
}

/// The most states a search labels (`u32` indexes) cost a paged array one
/// directory word per page and the pages that were written: indexes on both
/// sides of 2^31 and at the end of the `u32` range land in their own pages.
#[cfg(target_pointer_width = "64")]
#[test]
fn paged_array_of_four_billion_states_holds_only_the_pages_it_wrote() {
    let states = u32::MAX as usize;
    let page = page_entries::<WideEntry>() * std::mem::size_of::<WideEntry>();
    let mut labels = ZeroedArray::<WideEntry>::zeroed_as(states, true);
    assert_eq!(labels.len(), states);
    assert_eq!(labels.page_bytes(), 0);

    let touched = [0_u32, 1, (1 << 31) - 1, 1 << 31, u32::MAX - 1];
    for &index in &touched {
        labels.get_mut(index as usize)[3] = u64::from(index) + 1;
    }
    // Entries 0 and 1 share a page; 2^31 - 1 and 2^31 are a page apart.
    assert_eq!(labels.page_bytes(), 4 * page);
    for &index in &touched {
        assert_eq!(labels.get(index as usize)[3], u64::from(index) + 1);
    }
    assert_eq!(labels.get(2), [0; 7]);
    assert_eq!(labels.get(1 << 30), [0; 7]);
    assert_eq!(labels.get((1 << 31) + 1), [0; 7]);
    assert_eq!(labels.count_nonzero(), touched.len());

    labels.reset_as(states, &touched, false, true);
    assert_eq!(labels.count_nonzero(), 0);
    assert_eq!(
        labels.page_bytes(),
        4 * page,
        "pages stay for the next search"
    );
    assert_eq!(labels.get(u32::MAX as usize - 1), [0; 7]);
}

#[test]
#[should_panic(expected = "out of bounds")]
fn paged_array_checks_its_bounds() {
    let labels = ZeroedArray::<u64>::zeroed_as(10, true);
    labels.get(10);
}

#[test]
fn paged_array_frees_its_pages_past_the_retention_limit() {
    let entries = page_entries::<u64>();
    let page = entries * std::mem::size_of::<u64>();
    let pages = RETAINED_PAGE_BYTES / page + 1;
    let len = 4 * pages * entries;
    let mut labels = ZeroedArray::<u64>::zeroed_as(len, true);

    // One search within the limit: its pages stay, cleared.
    let touched = (0..pages - 1)
        .map(|page| (page * entries) as u32)
        .collect::<Vec<_>>();
    for &index in &touched {
        *labels.get_mut(index as usize) = 1;
    }
    assert_eq!(labels.page_bytes(), RETAINED_PAGE_BYTES);
    labels.reset_as(len, &touched, false, true);
    assert_eq!(labels.page_bytes(), RETAINED_PAGE_BYTES);
    assert_eq!(labels.count_nonzero(), 0);

    // A second search elsewhere takes the array past the limit.
    let touched = (2 * pages..2 * pages + 2)
        .map(|page| (page * entries) as u32)
        .collect::<Vec<_>>();
    for &index in &touched {
        *labels.get_mut(index as usize) = 2;
    }
    assert!(labels.page_bytes() > RETAINED_PAGE_BYTES);
    labels.reset_as(len, &touched, false, true);
    assert_eq!(labels.page_bytes(), 0);
    assert_eq!(labels.count_nonzero(), 0);

    // The array works on after its pages were freed.
    *labels.get_mut(len - 1) = 3;
    assert_eq!(labels.get(len - 1), 3);
    assert_eq!(labels.page_bytes(), page);
    // `release` frees pages whatever their number.
    labels.reset_as(len, &[(len - 1) as u32], true, true);
    assert_eq!((labels.page_bytes(), labels.get(len - 1)), (0, 0));
}

#[test]
fn search_labels_follow_the_search_memory_setting() {
    let states = 1 << 16;
    let search = |labels: &mut SearchLabels| {
        labels.prepare(states);
        assert_eq!(labels.cost.len(), states);
        assert_eq!(labels.cost.count_reached(), 0);
        assert_eq!(labels.link.count_linked(), 0);
        for (index, cost) in [(7, 3.0), (states - 1, 0.0), (1 << 12, -2.5), (7, 1.0)] {
            assert!(labels.update(index, cost, index as u32 + 1));
        }
        assert!(!labels.update(7, 1.0, 0));
        assert!(labels.cost.get(8).is_infinite());
        assert_eq!(labels.link.get(8), u32::MAX);
        (
            labels.touched.clone(),
            [7, states - 1, 1 << 12].map(|index| (labels.cost.get(index), labels.link.get(index))),
        )
    };
    let mut labels = SearchLabels::default();
    let dense = with_search_memory(SearchMemory::Dense, || {
        let found = search(&mut labels);
        assert!(!labels.cost.is_paged());
        found
    });
    // The same scratch moves to pages and back with the setting.
    let sparse = with_search_memory(SearchMemory::Sparse, || {
        let found = search(&mut labels);
        assert!(labels.cost.is_paged());
        let (cost, link) = labels.take_snapshot();
        assert_eq!((cost.get(7), link.get(7)), (1.0, 8));
        assert_eq!(cost.count_reached(), 3);
        found
    });
    assert_eq!(dense, sparse);
    with_search_memory(SearchMemory::Auto, || {
        assert_eq!(search(&mut labels), dense);
        assert!(!labels.cost.is_paged());
        // From the threshold on, `Auto` pages the labels.
        labels.prepare(SPARSE_SEARCH_STATES);
        assert!(labels.cost.is_paged());
        assert_eq!(labels.cost.len(), SPARSE_SEARCH_STATES);
        assert!(labels.update(SPARSE_SEARCH_STATES - 1, 4.0, 2));
        assert_eq!(labels.cost.get(SPARSE_SEARCH_STATES - 1), 4.0);
        labels.prepare(states);
        assert!(!labels.cost.is_paged());
        assert_eq!(labels.cost.count_reached(), 0);
    });
}

#[test]
fn cost_and_link_encodings_round_trip_bit_for_bit() {
    let costs = [
        f64::INFINITY,
        f64::NEG_INFINITY,
        0.0,
        -0.0,
        1.0 / 1024.0,
        -15.0,
        f64::MIN_POSITIVE / 2.0,
        f64::MAX,
        f64::NAN,
    ];
    for cost in costs {
        assert_eq!(decode_cost(encode_cost(cost)).to_bits(), cost.to_bits());
    }
    assert_eq!(encode_cost(f64::INFINITY), 0);
    for link in [u32::MAX, 0, 1, u32::MAX - 1] {
        assert_eq!(decode_link(encode_link(link)), link);
    }
    assert_eq!(encode_link(u32::MAX), 0);
}

#[test]
fn small_search_dirties_only_touched_states_and_reset_clears_them() {
    let states = 1 << 22;
    let mut labels = SearchLabels::default();
    labels.prepare(states);
    assert_eq!(labels.cost.len(), states);
    assert!(labels.cost.get(states - 1).is_infinite());
    assert_eq!(labels.link.get(states - 1), u32::MAX);

    for (index, cost) in [(7, 3.0), (states - 1, 0.0), (1 << 20, -2.5), (7, 1.0)] {
        assert!(labels.update(index, cost, index as u32 + 1));
    }
    assert!(
        !labels.update(7, 1.0, 0),
        "an equal cost is not an improvement"
    );
    assert!(!labels.update(8, f64::INFINITY, 0));
    assert_eq!(labels.touched.len(), 3);
    assert_eq!(labels.cost.count_reached(), 3);
    assert_eq!(labels.link.count_linked(), 3);
    assert_eq!(labels.cost.get(7), 1.0);
    assert_eq!(labels.cost.get(states - 1), 0.0);
    assert_eq!(labels.link.get(1 << 20), (1 << 20) + 1);

    labels.prepare(states);
    assert!(labels.touched.is_empty());
    assert_eq!(labels.cost.len(), states);
    assert_eq!(labels.cost.count_reached(), 0);
    assert_eq!(labels.link.count_linked(), 0);
}

#[test]
fn large_search_releases_the_buffers() {
    let states = 64;
    let mut labels = SearchLabels::default();
    labels.prepare(states);
    for index in 0..=states / RELEASE_DIVISOR {
        labels.update(index, 1.0, 0);
    }
    assert!(release_after(states, labels.touched.len()));
    labels.prepare(states);
    assert_eq!(labels.touched.capacity(), 0);
    assert_eq!(labels.cost.len(), states);
    assert_eq!(labels.cost.count_reached(), 0);
    assert_eq!(labels.link.count_linked(), 0);
}

#[test]
fn snapshots_hold_the_touched_entries() {
    let states = 1024;
    let mut labels = SearchLabels::default();
    labels.prepare(states);
    labels.update(3, 2.0, 1);
    let (cost, link) = labels.take_snapshot();
    assert_eq!((cost.get(3), link.get(3)), (2.0, 1));
    assert_eq!(cost.count_reached(), 1);
    assert_eq!(labels.cost.get(3), 2.0, "a sparse snapshot copies");

    for index in 0..states {
        labels.update(index, 1.0, 0);
    }
    let (cost, link) = labels.take_snapshot();
    assert_eq!(cost.count_reached(), states);
    assert_eq!(link.get(5), 0);
    assert_eq!(labels.cost.len(), 0, "a dense snapshot moves the buffer");
    labels.prepare(states);
    assert_eq!(labels.cost.len(), states);
    assert_eq!(labels.cost.count_reached(), 0);
}
