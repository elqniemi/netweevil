//! What preparing a data set needs in memory, and what the machine has.
//!
//! An import holds the routable part of the source, the topology and the
//! state of the hierarchy build in memory, and a profile compile holds the
//! compiled profile. A data set that is too large for the machine ends with
//! the operating system killing the process, after minutes or hours and
//! without a message. The estimates here are made from file sizes before any
//! of that work starts.

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};
use netweevil_core::{MemoryLimit, RoadClass, SourceFormat};

use crate::compact::CompactionMode;

/// Memory that an import needs whatever the source is.
const BASE_BYTES: u64 = 200 << 20;

/// Bytes of memory for each byte of an OSM PBF extract, in hundredths: of an
/// extract with few roads for its size, and of one with many.
///
/// From imports of Zuid-Holland (0.2 GB, 18 directed edges per kB of
/// extract), the Netherlands (1.4 GB, 19 per kB) and Nordrhein-Westfalen
/// (0.9 GB, 30 per kB): above the base they peak at 2.2, 2.4 and 3.7 bytes
/// per byte. Nearly all of it is the heap of the import, which the
/// operating system cannot take back: with a limit of 3.1 GB the import of
/// the Netherlands, which peaks at 3.6 GB, is killed. The low figure is a
/// little under the lowest of the three. `docs/guides/continent-scale.md`
/// has the measurements.
const PBF_LOW_PERCENT: u64 = 200;
const PBF_HIGH_PERCENT: u64 = 370;

/// The same with `--compact=junction`, which leaves about half of the
/// edges: Zuid-Holland and the Netherlands peak at 1.4 and 1.8 bytes per
/// byte, about three quarters of what they do without it.
const PBF_JUNCTION_LOW_PERCENT: u64 = 130;
const PBF_JUNCTION_HIGH_PERCENT: u64 = 290;

/// Memory that an import or a profile compile is expected to need at its
/// peak.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryEstimate {
    /// What a network with few roads for the size of its files needs. A run
    /// with less memory than this is not expected to complete.
    pub low_bytes: u64,
    /// What a network with many roads for the size of its files uses.
    pub high_bytes: u64,
}

/// The memory an import of `source_bytes` of `format` needs. `None` for the
/// formats without an estimate: only OSM PBF extracts have one.
pub fn estimate_import_memory(
    source_bytes: u64,
    format: SourceFormat,
    compaction: Option<CompactionMode>,
    road_classes: &[RoadClass],
) -> Option<MemoryEstimate> {
    if format != SourceFormat::OsmPbf {
        return None;
    }
    let share = road_class_share_percent(road_classes);
    let (low, high) = match compaction {
        Some(CompactionMode::Junction) => (PBF_JUNCTION_LOW_PERCENT, PBF_JUNCTION_HIGH_PERCENT),
        // Removal within a tolerance keeps more nodes than junctions; how
        // many depends on the tolerance.
        Some(CompactionMode::Tolerance) => (PBF_JUNCTION_LOW_PERCENT, PBF_HIGH_PERCENT),
        None => (PBF_LOW_PERCENT, PBF_HIGH_PERCENT),
    };
    let scaled = |percent: u64| {
        let bytes = u128::from(source_bytes) * u128::from(percent) / 100 * share / 100;
        BASE_BYTES.saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX))
    };
    Some(MemoryEstimate {
        low_bytes: scaled(low),
        high_bytes: scaled(high),
    })
}

/// The share of the memory of a complete import that an import of only
/// `road_classes` needs, in percent; 100 without a filter.
///
/// Measured for one choice only: motorway, trunk, primary and secondary
/// with `--compact=junction`. Above the base, the Netherlands (1.4 GB)
/// peaks at 0.37 bytes per byte of extract and the Netherlands, Germany and
/// Poland together (8.4 GB) at 0.21. The floor and the figures of those four
/// classes sum to 14 percent, which puts both imports between the low and
/// the high estimate. The figures of the other classes are not measured:
/// they divide the rest by a rough share of the ways of each class. The
/// floor is for what does not shrink with the roads, such as the decode
/// buffers of the scan. `docs/guides/heavy-transport.md` has the measured
/// imports.
fn road_class_share_percent(road_classes: &[RoadClass]) -> u128 {
    if road_classes.is_empty() {
        return 100;
    }
    let share = |class: &RoadClass| -> u128 {
        match class {
            RoadClass::Motorway => 1,
            RoadClass::Trunk => 1,
            RoadClass::Primary => 2,
            RoadClass::Secondary => 4,
            RoadClass::Tertiary => 6,
            RoadClass::Residential => 28,
            RoadClass::Service => 20,
            RoadClass::Track => 12,
            RoadClass::Path => 19,
            RoadClass::Ferry | RoadClass::Unknown => 1,
        }
    };
    let mut seen = Vec::new();
    for class in road_classes {
        if !seen.contains(&class) {
            seen.push(class);
        }
    }
    (ROAD_CLASS_FLOOR_PERCENT + seen.into_iter().map(share).sum::<u128>()).min(100)
}

/// See [`road_class_share_percent`].
const ROAD_CLASS_FLOOR_PERCENT: u128 = 6;

static CHECK: AtomicBool = AtomicBool::new(true);

/// Turns the memory checks of this process on or off: that of
/// [`crate::import_dataset`], and that of the callers that ask
/// [`memory_check`] before a profile compile. They are on unless this is
/// called.
pub fn set_memory_check(on: bool) {
    CHECK.store(on, Ordering::Relaxed);
}

/// Whether the memory checks of this process are on.
pub fn memory_check() -> bool {
    CHECK.load(Ordering::Relaxed)
}

fn gigabytes(bytes: u64) -> String {
    let gigabytes = bytes as f64 / 1e9;
    if gigabytes < 10.0 {
        format!("{gigabytes:.1} GB")
    } else {
        format!("{gigabytes:.0} GB")
    }
}

/// Compares the estimate of an import with a limit. An error when the
/// import is not expected to complete; a warning when it may not.
pub fn check_import_memory(
    estimate: MemoryEstimate,
    limit: MemoryLimit,
    compaction: Option<CompactionMode>,
) -> Result<Option<String>> {
    let smaller = if compaction == Some(CompactionMode::Junction) {
        ""
    } else {
        ", or import with `--compact=junction`, which needs about a quarter less"
    };
    check(
        estimate,
        limit,
        "this import needs",
        &format!(
            "Import on a machine with more memory and copy the workspace{smaller}. \
             `--skip-memory-check` (NETWEEVIL_MEMORY_CHECK=off) imports anyway"
        ),
        "It may run out of memory if the extract has many roads for its size",
    )
}

/// Bytes of memory that a profile compile holds for each byte of the
/// topology and hierarchy bundles together, in hundredths.
///
/// A compile keeps the compiled profile in memory until it is written. From
/// compiles of the car profile on Zuid-Holland, the Netherlands and the
/// Netherlands with `--compact=junction`: they peak at 0.96, 0.89 and 0.93
/// bytes for each byte of the two bundles. With the lower-bound weights that
/// large networks store, Zuid-Holland and the Netherlands peak at 1.34 and
/// 1.19. `docs/guides/continent-scale.md` has the measurements.
const COMPILE_LOW_PERCENT: u64 = 85;
const COMPILE_HIGH_PERCENT: u64 = 110;
const COMPILE_BOUNDS_LOW_PERCENT: u64 = 115;
const COMPILE_BOUNDS_HIGH_PERCENT: u64 = 150;

/// The memory that compiling a profile needs on a data set whose topology
/// and hierarchy bundles have these sizes. `lower_bounds` says whether the
/// compile also stores lower-bound weights.
pub fn estimate_compile_memory(
    topology_bytes: u64,
    hierarchy_bytes: u64,
    lower_bounds: bool,
) -> MemoryEstimate {
    let (low, high) = if lower_bounds {
        (COMPILE_BOUNDS_LOW_PERCENT, COMPILE_BOUNDS_HIGH_PERCENT)
    } else {
        (COMPILE_LOW_PERCENT, COMPILE_HIGH_PERCENT)
    };
    let bundles = u128::from(topology_bytes) + u128::from(hierarchy_bytes);
    let scaled = |percent: u64| {
        let bytes = bundles * u128::from(percent) / 100;
        BASE_BYTES.saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX))
    };
    MemoryEstimate {
        low_bytes: scaled(low),
        high_bytes: scaled(high),
    }
}

/// Compares the estimate of a profile compile with a limit. An error when
/// the compile is not expected to complete; a warning when it may not.
pub fn check_compile_memory(
    estimate: MemoryEstimate,
    limit: MemoryLimit,
) -> Result<Option<String>> {
    check(
        estimate,
        limit,
        "compiling this profile needs",
        "Compile on a machine with more memory and copy the workspace. `--skip-memory-check` \
         (NETWEEVIL_MEMORY_CHECK=off) compiles anyway",
        "It may run out of memory",
    )
}

/// An error with `advice` when the low figure of `estimate` is over `limit`,
/// a warning with `risk` when only the high figure is.
fn check(
    estimate: MemoryEstimate,
    limit: MemoryLimit,
    needs: &str,
    advice: &str,
    risk: &str,
) -> Result<Option<String>> {
    let has = format!(
        "this machine has {}{}",
        gigabytes(limit.bytes),
        if limit.control_group {
            " (the memory limit of its control group)"
        } else {
            ""
        }
    );
    let range = format!(
        "{} to {}",
        gigabytes(estimate.low_bytes),
        gigabytes(estimate.high_bytes)
    );
    if estimate.low_bytes > limit.bytes {
        bail!("{needs} about {range} of memory; {has}. {advice}");
    }
    Ok((estimate.high_bytes > limit.bytes)
        .then(|| format!("{needs} about {range} of memory; {has}. {risk}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    #[test]
    fn estimates_grow_with_the_extract_and_shrink_with_compaction() {
        let estimate = |bytes, compaction| {
            estimate_import_memory(bytes, SourceFormat::OsmPbf, compaction, &[]).expect("estimate")
        };
        let plain = estimate(30 * GB, None);
        assert!(plain.low_bytes > 55 * GB && plain.low_bytes < 65 * GB);
        assert!(plain.high_bytes > 100 * GB && plain.high_bytes < 120 * GB);
        let junction = estimate(30 * GB, Some(CompactionMode::Junction));
        assert!(junction.low_bytes < plain.low_bytes && junction.high_bytes < plain.high_bytes);
        let tolerance = estimate(30 * GB, Some(CompactionMode::Tolerance));
        assert_eq!(tolerance.low_bytes, junction.low_bytes);
        assert_eq!(tolerance.high_bytes, plain.high_bytes);
        // The base is there for an empty extract, and nothing overflows.
        assert_eq!(estimate(0, None).low_bytes, BASE_BYTES);
        assert_eq!(estimate(u64::MAX, None).high_bytes, u64::MAX);
        for format in [SourceFormat::OvertureParquet, SourceFormat::GeoPackage] {
            assert_eq!(estimate_import_memory(GB, format, None, &[]), None);
        }
    }

    /// The measured imports of main roads with `--compact=junction` lie
    /// between the low and the high estimate: 0.72 GB for the Netherlands
    /// (1.4 GB of extract) and 1.99 GB for the Netherlands, Germany and
    /// Poland (8.4 GB).
    #[test]
    fn the_estimate_follows_a_road_class_filter() {
        let main_roads = [
            RoadClass::Motorway,
            RoadClass::Trunk,
            RoadClass::Primary,
            RoadClass::Secondary,
        ];
        let estimate = |bytes: u64, classes: &[RoadClass]| {
            estimate_import_memory(
                bytes,
                SourceFormat::OsmPbf,
                Some(CompactionMode::Junction),
                classes,
            )
            .expect("estimate")
        };
        for (source_bytes, peak_bytes) in
            [(1_400_000_000, 724_492_000), (8_400_000_000, 1_987_044_000)]
        {
            let filtered = estimate(source_bytes, &main_roads);
            assert!(filtered.low_bytes < peak_bytes, "{source_bytes}");
            assert!(filtered.high_bytes > peak_bytes, "{source_bytes}");
            let complete = estimate(source_bytes, &[]);
            assert!(filtered.high_bytes < complete.low_bytes);
        }
        // More classes need more memory, a class twice counts once, and
        // every class together is a complete import.
        let two = estimate(8 * GB, &main_roads[..2]);
        assert!(two.low_bytes < estimate(8 * GB, &main_roads).low_bytes);
        assert_eq!(
            two,
            estimate(
                8 * GB,
                &[RoadClass::Trunk, RoadClass::Motorway, RoadClass::Trunk]
            )
        );
        let all = [
            RoadClass::Motorway,
            RoadClass::Trunk,
            RoadClass::Primary,
            RoadClass::Secondary,
            RoadClass::Tertiary,
            RoadClass::Residential,
            RoadClass::Service,
            RoadClass::Track,
            RoadClass::Path,
            RoadClass::Ferry,
        ];
        assert_eq!(estimate(8 * GB, &all), estimate(8 * GB, &[]));
    }

    #[test]
    fn an_import_that_cannot_fit_is_refused_with_both_numbers() {
        let estimate =
            estimate_import_memory(30 * GB, SourceFormat::OsmPbf, None, &[]).expect("estimate");
        let laptop = MemoryLimit {
            bytes: 16 * GB,
            control_group: false,
        };
        let error = check_import_memory(estimate, laptop, None)
            .expect_err("a continent does not fit in a laptop")
            .to_string();
        assert!(error.contains("needs about 60 GB to 111 GB"), "{error}");
        assert!(error.contains("this machine has 16 GB"), "{error}");
        assert!(error.contains("--compact=junction"), "{error}");
        assert!(error.contains("--skip-memory-check"), "{error}");

        let group = MemoryLimit {
            bytes: 16 * GB,
            control_group: true,
        };
        let error = check_import_memory(estimate, group, Some(CompactionMode::Junction))
            .expect_err("refused")
            .to_string();
        assert!(error.contains("control group"), "{error}");
        assert!(!error.contains("--compact=junction"), "{error}");

        // Between the two figures the import starts, with a warning.
        let workstation = MemoryLimit {
            bytes: 64 * GB,
            control_group: false,
        };
        let warning = check_import_memory(estimate, workstation, None).expect("starts");
        assert!(warning.is_some_and(|warning| warning.contains("may run out of memory")));
        let server = MemoryLimit {
            bytes: 256 * GB,
            control_group: false,
        };
        assert_eq!(
            check_import_memory(estimate, server, None).expect("fits"),
            None
        );
    }

    #[test]
    fn a_compile_that_cannot_fit_is_refused_with_both_numbers() {
        // The bundles of a continent: 60 GB of topology and hierarchy.
        let plain = estimate_compile_memory(32 * GB, 28 * GB, false);
        let bounds = estimate_compile_memory(32 * GB, 28 * GB, true);
        assert!(plain.low_bytes > 50 * GB && plain.high_bytes < 70 * GB);
        assert!(bounds.low_bytes > plain.low_bytes && bounds.high_bytes > plain.high_bytes);
        assert_eq!(
            estimate_compile_memory(u64::MAX, u64::MAX, true).high_bytes,
            u64::MAX
        );
        let laptop = MemoryLimit {
            bytes: 16 * GB,
            control_group: false,
        };
        let error = check_compile_memory(bounds, laptop)
            .expect_err("a continent does not compile in a laptop")
            .to_string();
        assert!(
            error.contains("compiling this profile needs about 69 GB to 90 GB"),
            "{error}"
        );
        assert!(error.contains("this machine has 16 GB"), "{error}");
        assert!(error.contains("--skip-memory-check"), "{error}");
        let workstation = MemoryLimit {
            bytes: 80 * GB,
            control_group: false,
        };
        let warning = check_compile_memory(bounds, workstation).expect("starts");
        assert!(warning.is_some_and(|warning| warning.contains("may run out of memory")));
        // A small data set needs no message.
        let small = estimate_compile_memory(300_000_000, 280_000_000, false);
        assert_eq!(check_compile_memory(small, laptop).expect("fits"), None);
    }
}
