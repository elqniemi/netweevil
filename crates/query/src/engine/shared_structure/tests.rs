use super::*;

#[test]
fn equal_arrays_share_one_allocation() {
    let interner = ArrayInterner::<u32>::new();
    let first = interner.intern(vec![1, 2, 3].into());
    let second = interner.intern(vec![1, 2, 3].into());
    let different = interner.intern(vec![1, 2, 4].into());
    assert!(first.same_values_in_memory(&second));
    assert!(!first.same_values_in_memory(&different));
}

#[test]
fn floats_are_compared_bit_for_bit() {
    let interner = ArrayInterner::<f64>::new();
    let positive = interner.intern(vec![0.0, f64::INFINITY].into());
    let negative = interner.intern(vec![-0.0, f64::INFINITY].into());
    assert!(!positive.same_values_in_memory(&negative));
    assert_eq!(negative[0].to_bits(), (-0.0_f64).to_bits());
}

#[test]
fn dropped_arrays_are_not_reused() {
    let interner = ArrayInterner::<u32>::new();
    drop(interner.intern(vec![7; 4].into()));
    let second = interner.intern(vec![7; 4].into());
    assert_eq!(second, vec![7; 4]);
    assert_eq!(interner.entries.lock().unwrap().len(), 1);
}

#[test]
fn arrays_with_fingerprints_share_by_fingerprint() {
    let interner = ArrayInterner::<u32>::new();
    let keyed = |values: Vec<u32>, key| KeyedColumn {
        values: values.into(),
        key: Some(key),
    };
    let first = interner.intern(keyed(vec![1, 2, 3], 7));
    let second = interner.intern(keyed(vec![1, 2, 3], 7));
    let different = interner.intern(keyed(vec![1, 2, 4], 8));
    assert!(first.same_values_in_memory(&second));
    assert!(!first.same_values_in_memory(&different));
    // An array built in memory finds a stored one by its contents.
    let built = interner.intern(vec![1, 2, 4].into());
    assert!(built.same_values_in_memory(&different));
}
