//! `netweevil bench bulk`: one bulk workload against a running API, once
//! through the JSON endpoint and once through the Arrow endpoint (and, for
//! route batches, the binary route stream), with a comparison of the values
//! both return.
//!
//! Each measurement runs from the start of the request to the point where
//! the client holds the values as arrays, so decoding counts.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use arrow_array::cast::AsArray;
use arrow_array::types::{Float64Type, Int8Type, UInt64Type};
use arrow_array::{Array, RecordBatch};
use clap::{Args, ValueEnum};
use netweevil_client::{Client, RouteStreamOptions};
use netweevil_columnar::frames::STATUS_OK;
use netweevil_columnar::wkb::geojson_geometry_wkb;
use netweevil_columnar::{MatrixMetric, MatrixTableRequest, RouteTableGeometry};
use netweevil_persist::write_json;
use netweevil_query::EngineMode;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{CorpusRow, DEFAULT_SNAP_DISTANCE_M, percentile, read_corpus};

/// Cells of one `POST /v1/matrix` request; the endpoint refuses more.
const JSON_MATRIX_CELLS: usize = 4_000_000;
/// Pairs of one JSON request, sized to stay under the 2 MB body limit.
const JSON_BATCH_PAIRS: usize = 20_000;
const JSON_OD_PAIRS: usize = 8_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum BulkWorkload {
    /// A `size x size` matrix: `/v1/matrix` and `/v1/arrow/matrix`.
    Matrix,
    /// `size` barebones routes: `/v1/route/barebones/batch`,
    /// `/v1/arrow/routes` and the route stream.
    Routes,
    /// `size` OD pairs: `/v1/od` and `/v1/arrow/od`.
    Od,
    /// Isochrone polygons of `size` origins: `/v1/service-area` and
    /// `/v1/arrow/service-area`.
    ServiceArea,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BulkBackend {
    /// The JSON endpoint.
    Json,
    /// The Arrow endpoint.
    Arrow,
    /// The binary route stream (routes workload only).
    Stream,
}

#[derive(Args, Debug)]
pub(crate) struct BenchBulkArgs {
    /// Base URL of a running `netweevil api serve`.
    #[arg(long, default_value = "http://127.0.0.1:8080")]
    url: String,
    /// Route corpus (CSV) from `bench corpus`; needs at least `size` rows.
    #[arg(long)]
    corpus: PathBuf,
    /// Kind of request to measure.
    #[arg(long, value_enum)]
    workload: BulkWorkload,
    /// Matrix side, pair count or origin count.
    #[arg(long, default_value_t = 1000)]
    size: usize,
    /// Interfaces to measure, in this order within each iteration.
    #[arg(long, value_enum, value_delimiter = ',', default_values_t = [BulkBackend::Json, BulkBackend::Arrow])]
    backends: Vec<BulkBackend>,
    /// Measured repetitions; the report gives medians.
    #[arg(long, default_value_t = 3)]
    iterations: usize,
    /// `profile_id` sent to the API; omitted means the server default.
    #[arg(long)]
    profile_id: Option<String>,
    /// Travel-time limit of the `service-area` workload, in seconds.
    #[arg(long, default_value_t = 600.0)]
    threshold_s: f64,
    /// Requests kept outstanding on the route stream.
    #[arg(long, default_value_t = 128)]
    stream_window: usize,
    /// Write the machine-readable report here.
    #[arg(long)]
    json: Option<PathBuf>,
}

impl std::fmt::Display for BulkBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Json => "json",
            Self::Arrow => "arrow",
            Self::Stream => "stream",
        })
    }
}

/// What one interface returned, as arrays in request order. A missing value
/// is infinite.
#[derive(Debug, Default)]
struct Values {
    time_s: Vec<f64>,
    distance_m: Vec<f64>,
    cost: Vec<f64>,
    /// WKB of the service area features.
    geometry: Vec<Vec<u8>>,
    /// Bytes of the response bodies.
    response_bytes: u64,
    requests: usize,
}

#[derive(Debug, Serialize)]
struct BackendReport {
    backend: BulkBackend,
    median_s: f64,
    min_s: f64,
    max_s: f64,
    response_bytes: u64,
    requests: usize,
    /// Median time of the JSON backend divided by this one's.
    #[serde(skip_serializing_if = "Option::is_none")]
    speedup_vs_json: Option<f64>,
}

#[derive(Debug, Default, Serialize)]
struct Identity {
    compared_values: usize,
    /// Values present in one answer and missing in the other.
    presence_mismatches: usize,
    max_relative_difference: f64,
    max_distance_difference_m: f64,
    geometry_mismatches: usize,
}

#[derive(Debug, Serialize)]
struct BulkReport {
    mode: &'static str,
    url: String,
    workload: String,
    size: usize,
    items: usize,
    iterations: usize,
    backends: Vec<BackendReport>,
    /// Each other backend compared with the first one.
    identity: Vec<(String, Identity)>,
}

fn post(client: &Client, path: &str, body: &serde_json::Value) -> Result<Vec<u8>> {
    let reply = client
        .request(
            "POST",
            path,
            Some("application/json"),
            &serde_json::to_vec(body)?,
        )
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    if reply.status != 200 {
        bail!(
            "POST {path} answered HTTP {}: {}",
            reply.status,
            String::from_utf8_lossy(&reply.body[..reply.body.len().min(400)])
        );
    }
    Ok(reply.body)
}

fn with_profile(mut body: serde_json::Value, profile_id: Option<&str>) -> serde_json::Value {
    if let Some(profile_id) = profile_id {
        body["profile_id"] = profile_id.into();
    }
    body
}

fn point(id: String, lon: f64, lat: f64) -> serde_json::Value {
    json!({"id": id, "lon": lon, "lat": lat})
}

#[derive(Deserialize)]
struct Envelope<T> {
    result: T,
}

#[derive(Deserialize)]
struct Totals {
    total_travel_time_s: Option<f64>,
    total_distance_m: Option<f64>,
    total_generalized_cost: Option<f64>,
}

impl Values {
    fn push_totals(&mut self, totals: &Totals) {
        self.time_s
            .push(totals.total_travel_time_s.unwrap_or(f64::INFINITY));
        self.distance_m
            .push(totals.total_distance_m.unwrap_or(f64::INFINITY));
        self.cost
            .push(totals.total_generalized_cost.unwrap_or(f64::INFINITY));
    }
}

fn matrix_json(client: &Client, args: &BenchBulkArgs, rows: &[CorpusRow]) -> Result<Values> {
    #[derive(Deserialize)]
    struct Body {
        cells: Vec<Totals>,
    }
    let point_set = |points: Vec<serde_json::Value>| {
        json!({
            "points": points,
            "snap": {"max_distance_m": DEFAULT_SNAP_DISTANCE_M},
            "connectivity": {"disconnected": "ignore_unreachable"}
        })
    };
    let destinations = rows
        .iter()
        .enumerate()
        .map(|(index, row)| point(format!("d{index}"), row.target_lon, row.target_lat))
        .collect::<Vec<_>>();
    let mut values = Values::default();
    for (chunk_index, chunk) in rows
        .chunks((JSON_MATRIX_CELLS / rows.len()).max(1))
        .enumerate()
    {
        let origins = chunk
            .iter()
            .enumerate()
            .map(|(index, row)| {
                point(
                    format!("o{chunk_index}_{index}"),
                    row.source_lon,
                    row.source_lat,
                )
            })
            .collect();
        let body = post(
            client,
            "/v1/matrix",
            &with_profile(
                json!({"request": {
                    "origins": point_set(origins),
                    "destinations": point_set(destinations.clone())
                }}),
                args.profile_id.as_deref(),
            ),
        )?;
        values.response_bytes += body.len() as u64;
        values.requests += 1;
        let parsed: Envelope<Body> =
            serde_json::from_slice(&body).context("decoding /v1/matrix")?;
        drop(body);
        for cell in &parsed.result.cells {
            values.push_totals(cell);
        }
    }
    Ok(values)
}

fn matrix_arrow(client: &Client, args: &BenchBulkArgs, rows: &[CorpusRow]) -> Result<Values> {
    let request = MatrixTableRequest {
        snap_max_distance_m: DEFAULT_SNAP_DISTANCE_M,
        ..MatrixTableRequest::new(
            rows.iter()
                .map(|row| [row.source_lon, row.source_lat])
                .collect(),
            rows.iter()
                .map(|row| [row.target_lon, row.target_lat])
                .collect(),
        )
    };
    let table = client
        .matrix(args.profile_id.as_deref(), &request, None, |_, _| true)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let take = |metric| -> Result<Vec<f64>> {
        Ok(table
            .values(metric)
            .context("matrix lacks a metric")?
            .to_vec())
    };
    Ok(Values {
        time_s: take(MatrixMetric::TravelTimeS)?,
        distance_m: take(MatrixMetric::DistanceM)?,
        cost: take(MatrixMetric::GeneralizedCost)?,
        // The stream is 8 bytes per value plus framing.
        response_bytes: (table.rows * table.columns * 3 * 8) as u64,
        requests: 1,
        ..Values::default()
    })
}

fn pairs_of(rows: &[CorpusRow]) -> Vec<[f64; 4]> {
    rows.iter()
        .map(|row| {
            [
                row.source_lon,
                row.source_lat,
                row.target_lon,
                row.target_lat,
            ]
        })
        .collect()
}

fn routes_json(client: &Client, args: &BenchBulkArgs, rows: &[CorpusRow]) -> Result<Values> {
    #[derive(Deserialize)]
    struct Body {
        travel_time_s: Vec<Option<f64>>,
        distance_m: Vec<Option<f64>>,
        generalized_cost: Vec<Option<f64>>,
    }
    let mut values = Values::default();
    for chunk in pairs_of(rows).chunks(JSON_BATCH_PAIRS) {
        let body = post(
            client,
            "/v1/route/barebones/batch",
            &with_profile(
                json!({"request": {
                    "pairs": chunk, "snap_max_distance_m": DEFAULT_SNAP_DISTANCE_M
                }}),
                args.profile_id.as_deref(),
            ),
        )?;
        values.response_bytes += body.len() as u64;
        values.requests += 1;
        let parsed: Body = serde_json::from_slice(&body).context("decoding the route batch")?;
        let fill = |values: Vec<Option<f64>>| {
            values
                .into_iter()
                .map(|value| value.unwrap_or(f64::INFINITY))
        };
        values.time_s.extend(fill(parsed.travel_time_s));
        values.distance_m.extend(fill(parsed.distance_m));
        values.cost.extend(fill(parsed.generalized_cost));
    }
    Ok(values)
}

fn float_column(batch: &RecordBatch, name: &str, out: &mut Vec<f64>) -> Result<()> {
    let column = batch
        .column_by_name(name)
        .with_context(|| format!("table has no {name} column"))?;
    if let Some(values) = column.as_primitive_opt::<Float64Type>() {
        out.extend(values.iter().map(|value| value.unwrap_or(f64::INFINITY)));
    } else if let Some(values) = column.as_primitive_opt::<UInt64Type>() {
        out.extend(
            values
                .iter()
                .map(|value| value.map_or(f64::INFINITY, |value| value as f64)),
        );
    } else {
        bail!("column {name} is not numeric");
    }
    Ok(())
}

fn batch_bytes(batches: &[RecordBatch]) -> u64 {
    batches
        .iter()
        .map(|batch| batch.get_array_memory_size() as u64)
        .sum()
}

fn routes_arrow(client: &Client, args: &BenchBulkArgs, rows: &[CorpusRow]) -> Result<Values> {
    let (_, batches) = client
        .routes(
            args.profile_id.as_deref(),
            EngineMode::Auto,
            &pairs_of(rows),
            DEFAULT_SNAP_DISTANCE_M,
            RouteTableGeometry::None,
            None,
            |_, _| true,
        )
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let mut values = Values {
        response_bytes: batch_bytes(&batches),
        requests: 1,
        ..Values::default()
    };
    for batch in &batches {
        float_column(batch, "travel_time_s", &mut values.time_s)?;
        float_column(batch, "distance_m", &mut values.distance_m)?;
        float_column(batch, "generalized_cost", &mut values.cost)?;
    }
    Ok(values)
}

fn routes_stream(client: &Client, args: &BenchBulkArgs, rows: &[CorpusRow]) -> Result<Values> {
    let mut stream = client
        .route_stream(&RouteStreamOptions {
            profile_id: args.profile_id.clone(),
            snap_max_distance_m: Some(DEFAULT_SNAP_DISTANCE_M),
            max_in_flight: args.stream_window,
            ..RouteStreamOptions::default()
        })
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let answers = stream
        .route_many(&pairs_of(rows))
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let mut values = Values {
        response_bytes: answers.len() as u64 * 40,
        requests: answers.len(),
        ..Values::default()
    };
    for answer in &answers {
        let ok = answer.status == STATUS_OK;
        let value = |value: f64| if ok { value } else { f64::INFINITY };
        values.time_s.push(value(answer.travel_time_s));
        values.distance_m.push(value(answer.distance_m as f64));
        values.cost.push(value(answer.generalized_cost));
    }
    Ok(values)
}

fn od_pairs(rows: &[CorpusRow], offset: usize) -> Vec<serde_json::Value> {
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let index = offset + index;
            json!({
                "pair_id": format!("p{index}"),
                "origin": point(format!("o{index}"), row.source_lon, row.source_lat),
                "destination": point(format!("d{index}"), row.target_lon, row.target_lat),
            })
        })
        .collect()
}

fn od_body(pairs: Vec<serde_json::Value>, profile_id: Option<&str>) -> serde_json::Value {
    with_profile(
        json!({"request": {
            "pairs": pairs,
            "snap": {"max_distance_m": DEFAULT_SNAP_DISTANCE_M},
            "connectivity": {"disconnected": "ignore_unreachable"}
        }}),
        profile_id,
    )
}

fn od_json(client: &Client, args: &BenchBulkArgs, rows: &[CorpusRow]) -> Result<Values> {
    #[derive(Deserialize)]
    struct Body {
        pairs: Vec<Totals>,
    }
    let mut values = Values::default();
    for (chunk_index, chunk) in rows.chunks(JSON_OD_PAIRS).enumerate() {
        let body = post(
            client,
            "/v1/od",
            &od_body(
                od_pairs(chunk, chunk_index * JSON_OD_PAIRS),
                args.profile_id.as_deref(),
            ),
        )?;
        values.response_bytes += body.len() as u64;
        values.requests += 1;
        let parsed: Envelope<Body> = serde_json::from_slice(&body).context("decoding /v1/od")?;
        for pair in &parsed.result.pairs {
            values.push_totals(pair);
        }
    }
    Ok(values)
}

fn od_arrow(client: &Client, args: &BenchBulkArgs, rows: &[CorpusRow]) -> Result<Values> {
    let body = serde_json::to_vec(&od_body(od_pairs(rows, 0), args.profile_id.as_deref()))?;
    let (_, batches) = client
        .table("/v1/arrow/od", &body)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let mut values = Values {
        response_bytes: batch_bytes(&batches),
        requests: 1,
        ..Values::default()
    };
    for batch in &batches {
        float_column(batch, "total_travel_time_s", &mut values.time_s)?;
        float_column(batch, "total_distance_m", &mut values.distance_m)?;
        float_column(batch, "total_generalized_cost", &mut values.cost)?;
    }
    Ok(values)
}

fn service_area_body(args: &BenchBulkArgs, rows: &[CorpusRow]) -> serde_json::Value {
    with_profile(
        json!({"request": {
            "analysis_id": "bench",
            "origins": rows.iter().enumerate().map(|(index, row)| {
                point(format!("o{index}"), row.source_lon, row.source_lat)
            }).collect::<Vec<_>>(),
            "thresholds": [{"limit": args.threshold_s, "metric": "travel_time_s"}],
            "snap": {"max_distance_m": DEFAULT_SNAP_DISTANCE_M},
            "output_mode": "polygon",
            "multi_origin_mode": "overlap"
        }}),
        args.profile_id.as_deref(),
    )
}

fn service_area_json(client: &Client, args: &BenchBulkArgs, rows: &[CorpusRow]) -> Result<Values> {
    #[derive(Deserialize)]
    struct Body {
        #[serde(default)]
        features: Vec<Feature>,
    }
    #[derive(Deserialize)]
    struct Feature {
        threshold_limit: f64,
        geometry: Option<serde_json::Value>,
    }
    let body = post(client, "/v1/service-area", &service_area_body(args, rows))?;
    let parsed: Envelope<Body> =
        serde_json::from_slice(&body).context("decoding /v1/service-area")?;
    let mut values = Values {
        response_bytes: body.len() as u64,
        requests: 1,
        ..Values::default()
    };
    for feature in &parsed.result.features {
        values.time_s.push(feature.threshold_limit);
        values.geometry.push(match &feature.geometry {
            Some(geometry) if !geometry.is_null() => geojson_geometry_wkb(geometry)?,
            _ => Vec::new(),
        });
    }
    Ok(values)
}

fn service_area_arrow(client: &Client, args: &BenchBulkArgs, rows: &[CorpusRow]) -> Result<Values> {
    let body = serde_json::to_vec(&service_area_body(args, rows))?;
    let (_, batches) = client
        .table("/v1/arrow/service-area", &body)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let mut values = Values {
        response_bytes: batch_bytes(&batches),
        requests: 1,
        ..Values::default()
    };
    for batch in &batches {
        float_column(batch, "threshold_limit", &mut values.time_s)?;
        let geometry = batch
            .column_by_name("geometry")
            .context("table has no geometry column")?
            .as_binary::<i32>();
        // Reading the status dictionary checks that labels decode.
        let kinds = batch
            .column_by_name("geometry_type")
            .context("table has no geometry_type column")?
            .as_dictionary::<Int8Type>();
        anyhow::ensure!(kinds.len() == geometry.len(), "ragged table");
        for value in geometry.iter() {
            values.geometry.push(value.unwrap_or_default().to_vec());
        }
    }
    Ok(values)
}

fn run(
    client: &Client,
    args: &BenchBulkArgs,
    rows: &[CorpusRow],
    backend: BulkBackend,
) -> Result<Values> {
    match (args.workload, backend) {
        (BulkWorkload::Matrix, BulkBackend::Json) => matrix_json(client, args, rows),
        (BulkWorkload::Matrix, BulkBackend::Arrow) => matrix_arrow(client, args, rows),
        (BulkWorkload::Routes, BulkBackend::Json) => routes_json(client, args, rows),
        (BulkWorkload::Routes, BulkBackend::Arrow) => routes_arrow(client, args, rows),
        (BulkWorkload::Routes, BulkBackend::Stream) => routes_stream(client, args, rows),
        (BulkWorkload::Od, BulkBackend::Json) => od_json(client, args, rows),
        (BulkWorkload::Od, BulkBackend::Arrow) => od_arrow(client, args, rows),
        (BulkWorkload::ServiceArea, BulkBackend::Json) => service_area_json(client, args, rows),
        (BulkWorkload::ServiceArea, BulkBackend::Arrow) => service_area_arrow(client, args, rows),
        (_, BulkBackend::Stream) => bail!("the stream backend serves the routes workload only"),
    }
}

fn compare(reference: &Values, other: &Values) -> Result<Identity> {
    anyhow::ensure!(
        reference.time_s.len() == other.time_s.len()
            && reference.geometry.len() == other.geometry.len(),
        "the backends returned {} and {} items",
        reference.time_s.len(),
        other.time_s.len()
    );
    let mut identity = Identity::default();
    let relative = |left: &[f64], right: &[f64], identity: &mut Identity| {
        for (left, right) in left.iter().zip(right) {
            identity.compared_values += 1;
            if left.is_finite() != right.is_finite() {
                identity.presence_mismatches += 1;
            } else if left.is_finite() {
                let scale = left.abs().max(right.abs());
                if scale > 0.0 {
                    identity.max_relative_difference = identity
                        .max_relative_difference
                        .max((left - right).abs() / scale);
                }
            }
        }
    };
    relative(&reference.time_s, &other.time_s, &mut identity);
    relative(&reference.cost, &other.cost, &mut identity);
    for (left, right) in reference.distance_m.iter().zip(&other.distance_m) {
        identity.compared_values += 1;
        if left.is_finite() && right.is_finite() {
            identity.max_distance_difference_m =
                identity.max_distance_difference_m.max((left - right).abs());
        } else if left.is_finite() != right.is_finite() {
            identity.presence_mismatches += 1;
        }
    }
    identity.geometry_mismatches = reference
        .geometry
        .iter()
        .zip(&other.geometry)
        .filter(|(left, right)| left != right)
        .count();
    Ok(identity)
}

pub(crate) fn bench_bulk(args: BenchBulkArgs) -> Result<()> {
    if args.iterations == 0 || args.size == 0 {
        bail!("--iterations and --size must be at least 1");
    }
    if args.backends.is_empty() {
        bail!("--backends must name at least one backend");
    }
    let mut rows = read_corpus(&args.corpus)?;
    if rows.len() < args.size {
        bail!(
            "the corpus has {} rows; --size {} needs at least as many (see `bench corpus --count`)",
            rows.len(),
            args.size
        );
    }
    rows.truncate(args.size);
    let client = Client::new(&args.url, Some(Duration::from_secs(3600)))?;

    let mut samples: Vec<Vec<f64>> = vec![Vec::new(); args.backends.len()];
    let mut last: Vec<Option<Values>> = args.backends.iter().map(|_| None).collect();
    for iteration in 0..args.iterations {
        for (index, &backend) in args.backends.iter().enumerate() {
            let started = Instant::now();
            let values = run(&client, &args, &rows, backend)?;
            let elapsed = started.elapsed().as_secs_f64();
            eprintln!(
                "[bench] iteration {} {backend}: {elapsed:.3} s",
                iteration + 1
            );
            samples[index].push(elapsed);
            last[index] = Some(values);
        }
    }

    let median = |samples: &[f64]| {
        let mut sorted = samples.to_vec();
        sorted.sort_by(f64::total_cmp);
        percentile(&sorted, 0.5)
    };
    let json_median = args
        .backends
        .iter()
        .position(|backend| *backend == BulkBackend::Json)
        .map(|index| median(&samples[index]));
    let backends = args
        .backends
        .iter()
        .enumerate()
        .map(|(index, &backend)| {
            let values = last[index].as_ref().expect("every backend ran");
            let median_s = median(&samples[index]);
            BackendReport {
                backend,
                median_s,
                min_s: samples[index].iter().copied().fold(f64::INFINITY, f64::min),
                max_s: samples[index].iter().copied().fold(0.0, f64::max),
                response_bytes: values.response_bytes,
                requests: values.requests,
                speedup_vs_json: json_median
                    .filter(|_| backend != BulkBackend::Json)
                    .map(|json| json / median_s),
            }
        })
        .collect::<Vec<_>>();
    let reference = last[0].as_ref().expect("every backend ran");
    let identity = args
        .backends
        .iter()
        .enumerate()
        .skip(1)
        .map(|(index, backend)| {
            Ok((
                format!("{backend} vs {}", args.backends[0]),
                compare(reference, last[index].as_ref().expect("every backend ran"))?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let report = BulkReport {
        mode: "bulk",
        url: args.url.clone(),
        workload: format!("{:?}", args.workload).to_lowercase(),
        size: args.size,
        items: reference.time_s.len(),
        iterations: args.iterations,
        backends,
        identity,
    };

    println!("netweevil bench bulk");
    println!("  url            {}", report.url);
    println!(
        "  workload       {} (size {}, {} items)",
        report.workload, report.size, report.items
    );
    println!("  iterations     {}", report.iterations);
    println!();
    println!("  backend    median s      min s      max s   requests   response MiB   vs json");
    for backend in &report.backends {
        println!(
            "  {:<8} {:>10.3} {:>10.3} {:>10.3} {:>10} {:>14.1}   {}",
            backend.backend.to_string(),
            backend.median_s,
            backend.min_s,
            backend.max_s,
            backend.requests,
            backend.response_bytes as f64 / (1024.0 * 1024.0),
            backend
                .speedup_vs_json
                .map_or_else(|| "-".to_string(), |speedup| format!("{speedup:.1}x")),
        );
    }
    for (label, identity) in &report.identity {
        println!();
        println!("  {label}: {} values compared", identity.compared_values);
        println!(
            "    presence mismatches {}   max relative difference {:.3e}   max distance difference {} m   geometry mismatches {}",
            identity.presence_mismatches,
            identity.max_relative_difference,
            identity.max_distance_difference_m,
            identity.geometry_mismatches
        );
    }
    if let Some(path) = args.json.as_deref() {
        write_json(path, &report)?;
        println!();
        println!("report written to {}", path.display());
    }
    Ok(())
}
