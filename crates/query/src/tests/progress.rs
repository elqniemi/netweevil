//! Progress stages and cancellation of the long analyses.
//!
//! Each analysis runs three ways: on one thread with an observer that hears
//! every unit, so each stage is seen to end complete; on all threads, where
//! the last stage must end complete; and with a handle that is cancelled
//! before the run and at the start of each stage, which must end the run
//! with [`Cancelled`].

use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use anyhow::Result;
use netweevil_core::progress::{self, Cancelled, Progress};
use serde_json::json;

use super::fixtures::*;
use super::sparse_matrix::{Lcg, grid, grid_point, points};
use crate::{
    AccessibilityCategoryRequest, AccessibilityRequest, BarebonesBatchRequest, BarebonesGeometry,
    BetweennessRequest, CostMatrixRequest, EngineMode, LabeledPoint, OdPairsDocument,
    PointSetDocument, PreparedRoutingEngine, ScenarioBatchRequest, ServiceAreaRequest,
    ServiceAreaSequenceRequest, SparseCostRequest, TemporalRequestOptions, TripRequest,
    WeightedPoint,
};

/// The stages `work` goes through, each with its last `(done, total)`.
/// The work runs on a pool of one thread, where no update is skipped.
fn stages_of<R: Send>(work: impl FnOnce() -> R + Send) -> (R, Vec<(String, u64, u64)>) {
    let seen = Arc::new(Mutex::new(Vec::<(String, u64, u64)>::new()));
    let sink = Arc::clone(&seen);
    let handle = Progress::with_observer(
        Duration::ZERO,
        Box::new(move |snapshot| {
            let mut seen = sink.lock().unwrap();
            match seen.last_mut() {
                Some(last) if last.0 == snapshot.stage && snapshot.done >= last.1 => {
                    (last.1, last.2) = (snapshot.done, snapshot.total);
                }
                _ => seen.push((snapshot.stage.clone(), snapshot.done, snapshot.total)),
            }
        }),
    );
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    let result = pool.install(|| progress::scope(&handle, work));
    let stages = seen.lock().unwrap().clone();
    (result, stages)
}

/// The error of `work` under a handle that is cancelled when stage `at`
/// opens, or before the run without one.
fn error_when_cancelled<R>(at: Option<&str>, work: impl FnOnce() -> Result<R>) -> anyhow::Error {
    let slot = Arc::new(OnceLock::<Weak<Progress>>::new());
    let stage = at.map(str::to_string);
    let cancel = Arc::clone(&slot);
    // The interval keeps the observer to the opening of each stage.
    let handle = Progress::with_observer(
        Duration::from_secs(3600),
        Box::new(move |snapshot| {
            if stage.as_deref() == Some(snapshot.stage.as_str())
                && let Some(handle) = cancel.get().and_then(Weak::upgrade)
            {
                handle.cancel();
            }
        }),
    );
    slot.set(Arc::downgrade(&handle)).unwrap();
    if at.is_none() {
        handle.cancel();
    }
    match progress::scope(&handle, work) {
        Ok(_) => panic!("a run cancelled at {at:?} returned a result"),
        Err(error) => error,
    }
}

/// Checks the stages of `work`, which must be `expected` in this order.
pub(super) fn assert_progress<R: Send>(expected: &[&str], work: impl Fn() -> Result<R> + Sync) {
    let (result, stages) = stages_of(&work);
    result.expect("the analysis succeeds under a progress handle");
    assert_eq!(
        stages
            .iter()
            .map(|(name, ..)| name.as_str())
            .collect::<Vec<_>>(),
        expected
    );
    for (name, done, total) in &stages {
        assert_eq!(done, total, "stage {name:?} ends complete");
    }

    let handle = Progress::new();
    progress::scope(&handle, &work).expect("the analysis succeeds on all threads");
    let last = handle.snapshot();
    assert_eq!(last.stage, *expected.last().unwrap());
    assert_eq!(last.done, last.total, "the last stage ends complete");

    for at in std::iter::once(None).chain(expected.iter().copied().map(Some)) {
        let error = error_when_cancelled(at, &work);
        assert!(
            error.downcast_ref::<Cancelled>().is_some(),
            "cancelled at {at:?}: {error:#}"
        );
    }
}

pub(super) fn engines() -> (PreparedRoutingEngine, PreparedRoutingEngine) {
    let (topology, metrics) = grid();
    (
        cch_engine(topology.clone(), &metrics),
        exact_engine(topology, metrics),
    )
}

pub(super) fn document(points: Vec<LabeledPoint>) -> PointSetDocument {
    PointSetDocument {
        snap: snap_within(150.0),
        ..point_set(points)
    }
}

fn timed() -> TemporalRequestOptions {
    TemporalRequestOptions {
        departure_time: Some("2026-07-10T10:00:00Z".to_string()),
        ..Default::default()
    }
}

/// Every origin to every destination, as an OD batch.
pub(super) fn all_pairs(
    origins: &[LabeledPoint],
    destinations: &[LabeledPoint],
) -> OdPairsDocument {
    OdPairsDocument {
        snap: snap_within(150.0),
        ..od_pairs(
            origins
                .iter()
                .flat_map(|origin| {
                    destinations.iter().map(|destination| {
                        od_pair(
                            &format!("{}-{}", origin.id, destination.id),
                            origin.clone(),
                            destination.clone(),
                        )
                    })
                })
                .collect(),
        )
    }
}

#[test]
fn matrices_report_progress_and_stop_when_cancelled() {
    let (accelerated, exact) = engines();
    let origins = document(points(&mut Lcg(3), "o", 7));
    let destinations = document(points(&mut Lcg(5), "d", 5));
    assert_progress(
        &[
            "snap points",
            "endpoint searches",
            "matrix cells",
            "result rows",
        ],
        || accelerated.execute_matrix(&origins, &destinations),
    );
    assert_progress(&["snap points", "matrix cells"], || {
        exact.execute_matrix(&origins, &destinations)
    });

    let timed_origins = PointSetDocument {
        temporal: timed(),
        ..origins.clone()
    };
    assert_progress(&["matrix cells"], || {
        exact.execute_matrix(&timed_origins, &destinations)
    });
}

#[test]
fn a_matrix_with_deferred_cells_counts_each_cell_once() {
    // The hierarchy path of some cells runs over the banned sequence; those
    // cells are answered in the second pass.
    let engine = cch_engine(multi_edge_restricted_topology(), &restricted_metrics());
    let lons = [6.0, 6.0005, 6.0012, 6.0008, 6.0022, 6.0024, 6.0026, 6.003];
    let set = |lons: &[f64]| PointSetDocument {
        snap: snap_within(10.0),
        ..point_set(
            lons.iter()
                .map(|&lon| point(&lon.to_string(), lon, 53.0))
                .collect(),
        )
    };
    let (origins, destinations) = (set(&lons[..3]), set(&lons[3..]));
    assert_progress(
        &[
            "snap points",
            "endpoint searches",
            "matrix cells",
            "result rows",
        ],
        || engine.execute_matrix(&origins, &destinations),
    );
}

#[test]
fn od_batches_report_progress_and_stop_when_cancelled() {
    let (accelerated, exact) = engines();
    let origins = points(&mut Lcg(7), "o", 5);
    let destinations = points(&mut Lcg(9), "d", 4);
    let pairs = all_pairs(&origins, &destinations);
    assert_progress(
        &[
            "snap points",
            "endpoint searches",
            "od pairs",
            "result rows",
        ],
        || accelerated.execute_od(&pairs),
    );
    assert_progress(&["snap points", "od pairs"], || exact.execute_od(&pairs));

    let timed_pairs = OdPairsDocument {
        temporal: timed(),
        ..pairs.clone()
    };
    assert_progress(&["od pairs"], || exact.execute_od(&timed_pairs));
}

#[test]
fn cost_matrices_report_progress_and_stop_when_cancelled() {
    let (accelerated, exact) = engines();
    let origins = points(&mut Lcg(11), "o", 7);
    let destinations = points(&mut Lcg(13), "d", 5);
    let request = CostMatrixRequest {
        origins: &origins,
        destinations: &destinations,
        snap: snap_within(150.0),
        cost_model: None,
    };
    assert_progress(
        &[
            "snap points",
            "endpoint searches",
            "endpoint totals",
            "matrix rows",
            "matrix cells",
        ],
        || accelerated.cost_matrix(&request),
    );
    assert_progress(&["snap points", "matrix cells"], || {
        exact.cost_matrix(&request)
    });
}

#[test]
fn sparse_cost_matrices_report_progress_and_stop_when_cancelled() {
    let (accelerated, exact) = engines();
    let rows = points(&mut Lcg(17), "r", 40);
    let columns = points(&mut Lcg(19), "c", 8);
    let request = SparseCostRequest {
        rows: &rows,
        columns: &columns,
        rows_are_origins: true,
        snap: snap_within(150.0),
        cost_model: None,
        max_cost: Some(60.0),
        max_time_s: None,
        max_distance_m: None,
    };
    assert_progress(
        &[
            "snap points",
            "matrix columns",
            "matrix rows",
            "matrix cells",
        ],
        || accelerated.sparse_cost_matrix(&request),
    );
    assert_progress(&["matrix rows"], || exact.sparse_cost_matrix(&request));

    let time_limited = SparseCostRequest {
        max_cost: None,
        max_time_s: Some(60.0),
        ..request.clone()
    };
    assert_progress(
        &[
            "snap points",
            "time limit sample",
            "candidate columns",
            "candidate rows",
            "time limit sample",
            "matrix columns",
            "matrix rows",
            "matrix cells",
        ],
        || accelerated.sparse_cost_matrix(&time_limited),
    );
}

#[test]
fn accessibility_reports_progress_and_stops_when_cancelled() {
    let (accelerated, exact) = engines();
    let request = AccessibilityRequest {
        origins: document(points(&mut Lcg(23), "o", 10)),
        categories: ["shops", "schools"]
            .into_iter()
            .enumerate()
            .map(|(index, category)| AccessibilityCategoryRequest {
                category_id: category.to_string(),
                destinations: document(points(&mut Lcg(29 + index as u64), "d", 7)),
            })
            .collect(),
        thresholds_s: vec![30.0, 60.0],
        max_travel_time_s: 90.0,
        impedance: Default::default(),
    };
    for engine in [&accelerated, &exact] {
        assert_progress(
            &["snap points", "accessibility origins", "accessibility rows"],
            || engine.execute_accessibility(&request),
        );
    }
}

pub(super) fn service_area(origins: Vec<LabeledPoint>) -> ServiceAreaRequest {
    let mut request: ServiceAreaRequest = serde_json::from_value(json!({
        "analysis_id": "area",
        "thresholds": [
            {"limit": 30.0, "metric": "travel_time_s"},
            {"limit": 60.0, "metric": "travel_time_s"},
        ],
        "connectivity": {"disconnected": "ignore_unreachable"},
    }))
    .unwrap();
    request.origins = origins;
    request.snap = snap_within(150.0);
    request
}

#[test]
fn service_areas_report_progress_and_stop_when_cancelled() {
    let (accelerated, exact) = engines();
    let request = service_area(points(&mut Lcg(31), "o", 9));
    for engine in [&accelerated, &exact] {
        assert_progress(
            &[
                "snap points",
                "service areas",
                "service area bands",
                "service area features",
            ],
            || engine.execute_service_area(&request),
        );
    }
}

#[test]
fn service_area_sequences_count_their_frames() {
    let (_, exact) = engines();
    let sequence: ServiceAreaSequenceRequest = serde_json::from_value(json!({
        "sequence_id": "sequence",
        "departure_times": [
            "2026-07-10T10:00:00Z",
            "2026-07-10T11:00:00Z",
            "2026-07-10T12:00:00Z",
        ],
        "request": serde_json::to_value(service_area(vec![grid_point("o", 2.0, 3.0)])).unwrap(),
    }))
    .unwrap();
    assert_progress(&["frames"], || {
        exact.execute_service_area_sequence(&sequence)
    });
}

pub(super) fn weighted(points: Vec<LabeledPoint>) -> Vec<WeightedPoint> {
    points
        .into_iter()
        .map(|point| WeightedPoint {
            id: point.id,
            lon: point.lon,
            lat: point.lat,
            z: None,
            weight: 1.5,
        })
        .collect()
}

#[test]
fn betweenness_reports_progress_and_stops_when_cancelled() {
    let (accelerated, exact) = engines();
    let request = BetweennessRequest {
        analysis_id: "usage".to_string(),
        origins: weighted(points(&mut Lcg(37), "o", 6)),
        destinations: weighted(points(&mut Lcg(41), "d", 5)),
        snap: snap_within(150.0),
        temporal: Default::default(),
        max_od_pairs: 1_000,
        include_zero: false,
    };
    for engine in [&accelerated, &exact] {
        assert_progress(&["betweenness origins"], || {
            engine.execute_betweenness(&request)
        });
    }
    // Restriction sequences make it route pair by pair.
    let restricted = exact_engine(multi_edge_restricted_topology(), restricted_metrics());
    let pairwise = BetweennessRequest {
        origins: weighted(vec![point("a", 6.0, 53.0), point("b", 6.001, 53.0)]),
        destinations: weighted(vec![point("c", 6.002, 53.0), point("d", 6.003, 53.0)]),
        snap: snap_within(20.0),
        ..request
    };
    assert_progress(&["betweenness origins"], || {
        restricted.execute_betweenness(&pairwise)
    });
}

#[test]
fn scenario_batches_count_their_analyses() {
    let (_, exact) = engines();
    let origins = points(&mut Lcg(43), "o", 3);
    let destinations = points(&mut Lcg(47), "d", 3);
    let request: ScenarioBatchRequest = serde_json::from_value(json!({
        "batch_id": "batch",
        "scenarios": [
            {"id": "closed", "overlay": {
                "id": "closed",
                "features": [{"source_feature_id": 104, "force_closed": true}],
            }},
        ],
        "od": [{
            "analysis_id": "od",
            "request": serde_json::to_value(all_pairs(&origins, &destinations)).unwrap(),
        }],
        "matrices": [{
            "analysis_id": "matrix",
            "origins": serde_json::to_value(document(origins.clone())).unwrap(),
            "destinations": serde_json::to_value(document(destinations.clone())).unwrap(),
        }],
        "service_areas": [serde_json::to_value(service_area(origins.clone())).unwrap()],
    }))
    .unwrap();
    let (result, stages) = stages_of(|| crate::execute_scenario_batch(&exact, &request));
    result.expect("scenario batch");
    // Three analyses in the baseline and three under the scenario.
    assert_eq!(stages, vec![("scenario analyses".to_string(), 6, 6)]);
    assert_progress(&["scenario analyses"], || {
        crate::execute_scenario_batch(&exact, &request)
    });
}

#[test]
fn barebones_batches_report_progress_and_stop_when_cancelled() {
    let (accelerated, _) = engines();
    let origins = points(&mut Lcg(53), "o", 20);
    let destinations = points(&mut Lcg(59), "d", 20);
    let batch = BarebonesBatchRequest {
        pairs: origins
            .iter()
            .zip(&destinations)
            // The last point of each set is out of range of the network
            // and of valid coordinates.
            .take(19)
            .map(|(origin, destination)| [origin.lon, origin.lat, destination.lon, destination.lat])
            .collect(),
        snap_max_distance_m: 150.0,
        geometry: BarebonesGeometry::None,
    };
    assert_progress(&["snap points", "routes"], || {
        accelerated.execute_barebones_batch(&batch, EngineMode::Auto)
    });
}

#[test]
fn trips_report_progress_and_stop_when_cancelled() {
    let (accelerated, exact) = engines();
    let stops = [(1.0, 1.0), (6.0, 2.0), (3.0, 7.0), (7.0, 6.0), (2.0, 4.0)]
        .iter()
        .enumerate()
        .map(|(index, &(x, y))| {
            json!({
                "point": serde_json::to_value(grid_point(&format!("s{index}"), x, y)).unwrap(),
            })
        })
        .collect::<Vec<_>>();
    let request: TripRequest = serde_json::from_value(json!({
        "trip_id": "trip",
        "stops": stops,
        "snap": {"max_distance_m": 150.0},
    }))
    .unwrap();
    // The stop matrix, then the legs of the chosen order.
    assert_progress(
        &[
            "endpoint searches",
            "matrix cells",
            "result rows",
            "endpoint searches",
            "trip legs",
            "result rows",
        ],
        || accelerated.execute_trip(&request),
    );
    assert_progress(&["matrix cells", "trip legs"], || {
        exact.execute_trip(&request)
    });
}
