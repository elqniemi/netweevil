//! The low-memory mode gives the results of the default mode.
//!
//! Each analysis runs in the default mode and with a memory budget whose
//! blocks are forced small, so that a request of a few dozen points is
//! split into many blocks. The two results must be equal as JSON, which
//! covers every value, the row order and the counts.

use std::collections::BTreeMap;

use serde::Serialize;

use super::fixtures::*;
use super::progress::{all_pairs, assert_progress, document, engines, service_area};
use super::sparse_matrix::{Lcg, grid_point, points};
use crate::low_memory::{budget_of, tile_order, with_block_bytes};
use crate::{
    AccessibilityCategoryRequest, AccessibilityRequest, LabeledPoint, MEMORY_BUDGET_ENV,
    MemoryBudget, OdPairsDocument, PointSetDocument, PreparedRoutingEngine, ServiceAreaBandMode,
    ServiceAreaDirection, ServiceAreaMultiOriginMode, ServiceAreaOutputMode, ServiceAreaRequest,
    TemporalRequestOptions,
};

/// Bytes of one summary cell in a block; see `batch::tiled`.
const CELL_BYTES: u64 = 2_560;

fn budget(text: &str) -> MemoryBudget {
    text.parse().expect("a valid budget")
}

fn json(value: &impl Serialize) -> serde_json::Value {
    serde_json::to_value(value).expect("results serialize")
}

fn budgeted(temporal: &TemporalRequestOptions) -> TemporalRequestOptions {
    TemporalRequestOptions {
        memory_budget: Some(budget("64MB")),
        ..temporal.clone()
    }
}

fn budgeted_points(points: &PointSetDocument) -> PointSetDocument {
    PointSetDocument {
        temporal: budgeted(&points.temporal),
        ..points.clone()
    }
}

#[test]
fn budgets_parse_from_sizes_and_byte_counts() {
    for (text, bytes) in [
        ("512MB", 512_u64 << 20),
        ("2GB", 2 << 30),
        ("2gb", 2 << 30),
        ("2G", 2 << 30),
        ("2GiB", 2 << 30),
        (" 1.5 GB ", 3 << 29),
        ("800 M", 800 << 20),
        ("131072KB", 128 << 20),
        ("1TB", 1 << 40),
        ("1073741824", 1 << 30),
        ("67108864B", 64 << 20),
    ] {
        assert_eq!(budget(text).bytes(), bytes, "{text:?}");
    }
    for text in [
        "",
        "GB",
        "two GB",
        "2XB",
        "-2GB",
        "2GB extra",
        "1e3MB",
        "63MB",
        "0",
    ] {
        assert!(text.parse::<MemoryBudget>().is_err(), "{text:?}");
    }
    assert!(
        "63MB"
            .parse::<MemoryBudget>()
            .unwrap_err()
            .to_string()
            .contains("at least 64MB")
    );

    // Written back in the largest unit that is exact.
    for (text, written) in [
        ("2GB", "2GB"),
        ("1536MB", "1536MB"),
        ("1024MB", "1GB"),
        ("1.5GB", "1536MB"),
        ("67108865", "67108865B"),
    ] {
        assert_eq!(budget(text).to_string(), written);
    }
}

#[test]
fn budgets_read_from_request_documents() {
    let read = |value: serde_json::Value| serde_json::from_value::<TemporalRequestOptions>(value);
    assert_eq!(read(serde_json::json!({})).unwrap().memory_budget, None);
    assert_eq!(
        read(serde_json::json!({"memory_budget": "2GB"}))
            .unwrap()
            .memory_budget,
        Some(budget("2GB"))
    );
    assert_eq!(
        read(serde_json::json!({"memory_budget": 268_435_456}))
            .unwrap()
            .memory_budget,
        Some(budget("256MB"))
    );
    for invalid in [
        serde_json::json!({"memory_budget": "lots"}),
        serde_json::json!({"memory_budget": 1024}),
        serde_json::json!({"memory_budget": -1}),
        serde_json::json!({"memory_budget": true}),
    ] {
        assert!(read(invalid.clone()).is_err(), "{invalid}");
    }

    let written = json(&budgeted(&TemporalRequestOptions::default()));
    assert_eq!(written["memory_budget"], "64MB");
    // Absent by default, so stored requests do not change.
    assert!(
        json(&TemporalRequestOptions::default())
            .get("memory_budget")
            .is_none()
    );
}

#[test]
fn the_smallest_budget_of_a_request_binds_and_the_environment_is_the_default() {
    assert_eq!(
        budget_of([Some(budget("2GB")), None, Some(budget("512MB"))], None).unwrap(),
        Some(budget("512MB"))
    );
    // The environment is the default of a request without a budget.
    assert_eq!(budget_of([None], None).unwrap(), None);
    assert_eq!(budget_of([None], Some("  ")).unwrap(), None);
    assert_eq!(budget_of([None], Some("1GB")).unwrap(), Some(budget("1GB")));
    assert_eq!(
        budget_of([Some(budget("256MB"))], Some("1GB")).unwrap(),
        Some(budget("256MB"))
    );
    let invalid = budget_of([None], Some("plenty")).unwrap_err();
    assert!(format!("{invalid:#}").contains(MEMORY_BUDGET_ENV));
    // A request with its own budget does not read the variable.
    assert!(budget_of([Some(budget("256MB"))], Some("plenty")).is_ok());
}

#[test]
fn tile_order_visits_every_point_and_keeps_neighbours_together() {
    // A 16 x 16 lattice given row by row.
    let lattice = (0..256)
        .map(|index| (f64::from(index % 16), f64::from(index / 16)))
        .collect::<Vec<_>>();
    let order = tile_order(&lattice);
    let mut sorted = order.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, (0..256).collect::<Vec<u32>>());
    // Consecutive points of a Hilbert curve are lattice neighbours.
    for pair in order.windows(2) {
        let (from, to) = (lattice[pair[0] as usize], lattice[pair[1] as usize]);
        assert_eq!((from.0 - to.0).abs() + (from.1 - to.1).abs(), 1.0);
    }

    // Points at one place keep their input order; odd input is accepted.
    assert_eq!(tile_order(&[(4.0, 52.0); 5]), [0, 1, 2, 3, 4]);
    assert_eq!(tile_order(&[]), Vec::<u32>::new());
    assert_eq!(
        tile_order(&[(f64::NAN, 1.0), (2.0, f64::INFINITY)]).len(),
        2
    );
}

/// The matrix in the default mode, with a budget, and block by block: all
/// three must hold the same cells. Returns the number of blocks.
fn assert_matrix_modes_agree(
    engine: &PreparedRoutingEngine,
    origins: &PointSetDocument,
    destinations: &PointSetDocument,
    block_cells: u64,
) -> usize {
    let expected = engine.execute_matrix(origins, destinations);
    let tiled = with_block_bytes(block_cells * CELL_BYTES, || {
        engine.execute_matrix(&budgeted_points(origins), &budgeted_points(destinations))
    });
    let mut blocks = 0;
    let mut cells = BTreeMap::new();
    let streamed = with_block_bytes(block_cells * CELL_BYTES, || {
        engine.execute_matrix_blocks(origins, destinations, &mut |block| {
            blocks += 1;
            assert_eq!(
                block.cells.len(),
                block.origin_indices.len() * block.destination_indices.len()
            );
            let mut block_cells = block.cells.into_iter();
            for &origin in &block.origin_indices {
                for &destination in &block.destination_indices {
                    let cell = block_cells.next().unwrap();
                    assert!(
                        cells.insert((origin, destination), cell).is_none(),
                        "cell ({origin}, {destination}) is in two blocks"
                    );
                }
            }
            Ok(())
        })
    });
    let expected = match expected {
        Ok(expected) => expected,
        Err(error) => {
            assert_eq!(tiled.unwrap_err().to_string(), error.to_string());
            assert_eq!(streamed.unwrap_err().to_string(), error.to_string());
            return blocks;
        }
    };
    assert_eq!(json(&tiled.unwrap()), json(&expected));

    let streamed = streamed.unwrap();
    assert!(streamed.cells.is_empty());
    assert_eq!(
        json(&cells.into_values().collect::<Vec<_>>()),
        json(&expected.cells),
        "the blocks hold the cells of the default mode"
    );
    assert_eq!(
        json(&crate::MatrixResult {
            cells: Vec::new(),
            ..expected
        }),
        json(&streamed)
    );
    blocks
}

#[test]
fn low_memory_matrices_equal_the_default_ones() {
    let (accelerated, exact) = engines();
    // Points on the spurs and the island, a duplicate and one that does not
    // snap: unreachable pairs and failed cells are part of the comparison.
    let origins = document(points(&mut Lcg(101), "o", 9));
    let destinations = document(points(&mut Lcg(103), "d", 7));
    for engine in [&accelerated, &exact] {
        // 14 x 12 cells in blocks of 6: square blocks of 2 x 2.
        let blocks = assert_matrix_modes_agree(engine, &origins, &destinations, 6);
        assert_eq!(blocks, 7 * 6);

        let with_geometry = |points: &PointSetDocument| PointSetDocument {
            returns: full_geometry(),
            ..points.clone()
        };
        let blocks = assert_matrix_modes_agree(
            engine,
            &with_geometry(&origins),
            &with_geometry(&destinations),
            40,
        );
        assert!(blocks > 4, "{blocks} blocks");

        let ignoring = |points: &PointSetDocument| PointSetDocument {
            connectivity: crate::ConnectivityPolicy {
                disconnected: crate::DisconnectedNetworkMode::IgnoreUnreachable,
                ..Default::default()
            },
            ..points.clone()
        };
        assert_matrix_modes_agree(engine, &ignoring(&origins), &ignoring(&destinations), 30);
    }
}

#[test]
fn low_memory_matrices_handle_small_and_degenerate_requests() {
    let (accelerated, exact) = engines();
    let destinations = document(points(&mut Lcg(107), "d", 6));
    let one = document(vec![grid_point("only", 3.2, 4.1)]);
    let one_place = document(
        (0..9)
            .map(|index| grid_point(&format!("same{index}"), 5.0, 5.0))
            .collect(),
    );
    let unreachable = document(vec![
        grid_point("island", -1.4, 7.0),
        grid_point("far", 40.0, 40.0),
    ]);
    let empty = document(Vec::<LabeledPoint>::new());
    for engine in [&accelerated, &exact] {
        // One origin: one row of blocks.
        assert_eq!(assert_matrix_modes_agree(engine, &one, &destinations, 4), 3);
        assert_eq!(assert_matrix_modes_agree(engine, &destinations, &one, 4), 3);
        // Every origin in one tile.
        assert!(assert_matrix_modes_agree(engine, &one_place, &destinations, 9) > 6);
        // Nothing reachable, and nothing at all.
        assert_matrix_modes_agree(engine, &unreachable, &destinations, 5);
        assert_matrix_modes_agree(engine, &destinations, &unreachable, 5);
        assert_eq!(
            assert_matrix_modes_agree(engine, &empty, &destinations, 5),
            0
        );
        assert_eq!(
            assert_matrix_modes_agree(engine, &destinations, &empty, 5),
            0
        );
        // A block larger than the matrix is the whole matrix.
        assert_eq!(
            assert_matrix_modes_agree(engine, &one_place, &destinations, 1_000_000),
            1
        );
    }
}

/// As [`assert_matrix_modes_agree`], for an OD batch.
fn assert_od_modes_agree(
    engine: &PreparedRoutingEngine,
    document: &OdPairsDocument,
    block_pairs: u64,
) -> usize {
    let expected = engine.execute_od(document);
    let tiled = with_block_bytes(block_pairs * CELL_BYTES, || {
        engine.execute_od(&OdPairsDocument {
            temporal: budgeted(&document.temporal),
            ..document.clone()
        })
    });
    let mut blocks = 0;
    let mut pairs = BTreeMap::new();
    let streamed = with_block_bytes(block_pairs * CELL_BYTES, || {
        engine.execute_od_blocks(document, &mut |block| {
            blocks += 1;
            assert_eq!(block.pairs.len(), block.pair_indices.len());
            for (index, pair) in block.pair_indices.into_iter().zip(block.pairs) {
                assert!(
                    pairs.insert(index, pair).is_none(),
                    "pair {index} is in two blocks"
                );
            }
            Ok(())
        })
    });
    let expected = match expected {
        Ok(expected) => expected,
        Err(error) => {
            assert_eq!(tiled.unwrap_err().to_string(), error.to_string());
            assert_eq!(streamed.unwrap_err().to_string(), error.to_string());
            return blocks;
        }
    };
    assert_eq!(json(&tiled.unwrap()), json(&expected));

    let streamed = streamed.unwrap();
    assert!(streamed.pairs.is_empty());
    assert_eq!(
        json(&pairs.into_values().collect::<Vec<_>>()),
        json(&expected.pairs),
        "the blocks hold the pairs of the default mode"
    );
    assert_eq!(
        json(&crate::OdResult {
            pairs: Vec::new(),
            ..expected
        }),
        json(&streamed)
    );
    blocks
}

#[test]
fn low_memory_od_batches_equal_the_default_ones() {
    let (accelerated, exact) = engines();
    let origins = points(&mut Lcg(109), "o", 6);
    let destinations = points(&mut Lcg(113), "d", 5);
    let pairs = all_pairs(&origins, &destinations);
    // Few pairs per origin: the batch routes pair by pair.
    let sparse = OdPairsDocument {
        pairs: pairs.pairs.iter().step_by(7).cloned().collect(),
        ..pairs.clone()
    };
    let one = OdPairsDocument {
        pairs: pairs.pairs[..1].to_vec(),
        ..pairs.clone()
    };
    let empty = OdPairsDocument {
        pairs: Vec::new(),
        ..pairs.clone()
    };
    for engine in [&accelerated, &exact] {
        // 11 x 10 pairs in blocks of 8.
        assert_eq!(assert_od_modes_agree(engine, &pairs, 8), 14);
        assert!(assert_od_modes_agree(engine, &sparse, 3) > 4);
        assert_eq!(assert_od_modes_agree(engine, &one, 3), 1);
        assert_eq!(assert_od_modes_agree(engine, &empty, 3), 0);
        let with_geometry = OdPairsDocument {
            returns: full_geometry(),
            ..pairs.clone()
        };
        assert!(assert_od_modes_agree(engine, &with_geometry, 64) > 2);
    }
}

#[test]
fn low_memory_matrices_and_od_batches_report_progress_and_stop_when_cancelled() {
    let (accelerated, exact) = engines();
    let origins = points(&mut Lcg(127), "o", 5);
    let destinations = points(&mut Lcg(131), "d", 4);
    let pairs = OdPairsDocument {
        temporal: budgeted(&TemporalRequestOptions::default()),
        ..all_pairs(&origins, &destinations)
    };
    let (origins, destinations) = (
        budgeted_points(&document(origins)),
        budgeted_points(&document(destinations)),
    );
    for engine in [&accelerated, &exact] {
        // The blocks count in one stage of all cells.
        assert_progress(&["snap points", "matrix cells"], || {
            with_block_bytes(6 * CELL_BYTES, || {
                engine.execute_matrix(&origins, &destinations)
            })
        });
        assert_progress(&["snap points", "od pairs"], || {
            with_block_bytes(6 * CELL_BYTES, || engine.execute_od(&pairs))
        });
    }
}

#[test]
fn a_failing_sink_ends_a_block_wise_matrix() {
    let (accelerated, _) = engines();
    let origins = document(points(&mut Lcg(137), "o", 4));
    let destinations = document(points(&mut Lcg(139), "d", 4));
    let mut blocks = 0;
    let error = with_block_bytes(6 * CELL_BYTES, || {
        accelerated.execute_matrix_blocks(&origins, &destinations, &mut |_| {
            blocks += 1;
            anyhow::bail!("the disk is full")
        })
    })
    .unwrap_err();
    assert_eq!(blocks, 1);
    assert_eq!(error.to_string(), "the disk is full");
}

/// A budget with room for several worker threads.
fn roomy(temporal: &TemporalRequestOptions) -> TemporalRequestOptions {
    TemporalRequestOptions {
        memory_budget: Some(budget("8GB")),
        ..temporal.clone()
    }
}

/// Both modes give the same result, or fail with the same message.
fn assert_same<T: Serialize>(default: anyhow::Result<T>, low_memory: anyhow::Result<T>) {
    match (default, low_memory) {
        (Ok(default), Ok(low_memory)) => assert_eq!(json(&default), json(&low_memory)),
        (Err(default), Err(low_memory)) => {
            assert_eq!(format!("{default:#}"), format!("{low_memory:#}"))
        }
        (default, low_memory) => panic!(
            "the default mode {} and the low-memory mode {}",
            if default.is_ok() { "succeeds" } else { "fails" },
            if low_memory.is_ok() {
                "succeeds"
            } else {
                "fails"
            },
        ),
    }
}

/// Origins that share a place, one that does not snap and one on the
/// island, among `count` scattered ones.
fn mixed_origins(seed: u64, count: usize) -> Vec<LabeledPoint> {
    let mut origins = points(&mut Lcg(seed), "o", count);
    origins.insert(1, grid_point("twin-a", 3.0, 3.0));
    origins.push(grid_point("twin-b", 3.0, 3.0));
    origins.insert(3, grid_point("far", 40.0, 40.0));
    origins.push(grid_point("island", -1.4, 7.0));
    origins
}

fn accessibility(origins: Vec<LabeledPoint>) -> AccessibilityRequest {
    AccessibilityRequest {
        origins: document(origins),
        categories: ["shops", "schools"]
            .into_iter()
            .enumerate()
            .map(|(index, category)| AccessibilityCategoryRequest {
                category_id: category.to_string(),
                destinations: document(points(&mut Lcg(157 + index as u64), "d", 9)),
            })
            .collect(),
        thresholds_s: vec![30.0, 60.0],
        max_travel_time_s: 90.0,
        impedance: Default::default(),
    }
}

#[test]
fn low_memory_accessibility_equals_the_default() {
    let (accelerated, exact) = engines();
    let cases = [
        mixed_origins(149, 12),
        vec![grid_point("only", 3.2, 4.1)],
        (0..6)
            .map(|index| grid_point(&format!("same{index}"), 5.0, 5.0))
            .collect(),
        vec![grid_point("far", 40.0, 40.0)],
        // No origin at all: both modes refuse the request.
        Vec::new(),
    ];
    for engine in [&accelerated, &exact] {
        for origins in &cases {
            let request = accessibility(origins.clone());
            let low_memory = AccessibilityRequest {
                origins: PointSetDocument {
                    temporal: roomy(&request.origins.temporal),
                    ..request.origins.clone()
                },
                ..request.clone()
            };
            assert_same(
                engine.execute_accessibility(&request),
                engine.execute_accessibility(&low_memory),
            );
            // One expansion at a time, whatever its size.
            assert_same(
                engine.execute_accessibility(&request),
                with_block_bytes(1, || engine.execute_accessibility(&low_memory)),
            );
        }
    }
}

#[test]
fn low_memory_service_areas_equal_the_default_ones() {
    let (accelerated, exact) = engines();
    let base = service_area(mixed_origins(163, 8));
    let vary = |change: &dyn Fn(&mut ServiceAreaRequest)| {
        let mut request = base.clone();
        change(&mut request);
        request
    };
    let everything = |request: &mut ServiceAreaRequest| {
        request.returns.segments = true;
        request.output_mode = ServiceAreaOutputMode::Both;
    };
    let mut requests = Vec::new();
    for mode in [
        ServiceAreaMultiOriginMode::Overlap,
        ServiceAreaMultiOriginMode::Merge,
        ServiceAreaMultiOriginMode::Cut,
        ServiceAreaMultiOriginMode::Count,
    ] {
        requests.push(vary(&|request| request.multi_origin_mode = mode));
        requests.push(vary(&|request| {
            request.multi_origin_mode = mode;
            everything(request);
        }));
        requests.push(vary(&|request| {
            request.multi_origin_mode = mode;
            request.band_mode = ServiceAreaBandMode::Ring;
            everything(request);
        }));
        requests.push(vary(&|request| {
            request.multi_origin_mode = mode;
            request.band_mode = ServiceAreaBandMode::Unbanded;
            request.output_mode = ServiceAreaOutputMode::Network;
        }));
        requests.push(vary(&|request| {
            request.multi_origin_mode = mode;
            request.direction = ServiceAreaDirection::Inbound;
            everything(request);
        }));
        requests.push(vary(&|request| {
            request.multi_origin_mode = mode;
            request.returns.geometry = false;
            request.returns.per_threshold_summary = false;
            request.returns.diagnostics = false;
        }));
        // Past an output limit both modes refuse with the same counts.
        requests.push(vary(&|request| {
            request.multi_origin_mode = mode;
            everything(request);
            request.returns.max_features = 3;
        }));
        requests.push(vary(&|request| {
            request.multi_origin_mode = mode;
            everything(request);
            request.returns.max_segments = 5;
        }));
        requests.push(vary(&|request| {
            request.multi_origin_mode = mode;
            everything(request);
            request.returns.max_geometry_points = 7;
        }));
        // An origin that does not snap ends a request that does not ignore
        // it: the first such origin in request order is the one named.
        requests.push(vary(&|request| {
            request.multi_origin_mode = mode;
            request.connectivity = Default::default();
        }));
    }
    requests.push(service_area(vec![grid_point("only", 3.2, 4.1)]));
    requests.push(service_area(
        (0..5)
            .map(|index| grid_point(&format!("same{index}"), 5.0, 5.0))
            .collect(),
    ));
    requests.push(service_area(vec![grid_point("far", 40.0, 40.0)]));
    requests.push(service_area(Vec::new()));
    for engine in [&accelerated, &exact] {
        for request in &requests {
            let low_memory = ServiceAreaRequest {
                temporal: roomy(&request.temporal),
                ..request.clone()
            };
            assert_same(
                engine.execute_service_area(request),
                engine.execute_service_area(&low_memory),
            );
            assert_same(
                engine.execute_service_area(request),
                with_block_bytes(1, || engine.execute_service_area(&low_memory)),
            );
        }
    }
}

#[test]
fn low_memory_accessibility_and_service_areas_report_progress_and_stop_when_cancelled() {
    let (accelerated, exact) = engines();
    let request = accessibility(mixed_origins(167, 6));
    let reachability = AccessibilityRequest {
        origins: PointSetDocument {
            temporal: roomy(&request.origins.temporal),
            ..request.origins.clone()
        },
        ..request
    };
    let areas = service_area(mixed_origins(173, 6));
    for mode in [
        ServiceAreaMultiOriginMode::Overlap,
        ServiceAreaMultiOriginMode::Merge,
    ] {
        let areas = ServiceAreaRequest {
            temporal: roomy(&areas.temporal),
            multi_origin_mode: mode,
            ..areas.clone()
        };
        for engine in [&accelerated, &exact] {
            // Overlapping areas are built per origin, inside the one stage.
            let stages: &[&str] = match mode {
                ServiceAreaMultiOriginMode::Overlap => &["snap points", "service areas"],
                _ => &["snap points", "service areas", "service area features"],
            };
            assert_progress(stages, || engine.execute_service_area(&areas));
        }
    }
    for engine in [&accelerated, &exact] {
        assert_progress(&["snap points", "accessibility origins"], || {
            engine.execute_accessibility(&reachability)
        });
    }
}
