//! `POST /v1/demand/distribute`: custom points and polygons onto weighted
//! points or H3 cells, keeping the total.

use axum::Json;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use netweevil_demand::{
    CellMeasure, DistributeOptions, DistributeReport, Distributed, ReadOptions, WeightedPoint,
    distribute, geojson_features, reproject, targets_from_features,
    write::{points_geojson, store_layer},
};
use netweevil_h3::{cells_geojson, parse_resolution};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::ApiError;
use crate::geojson::geojson_response;
use crate::h3::{H3FormatQuery, bad_request, layers::LAYER_WRITES, wants_geojson};
use crate::state::ApiState;

/// Most cells one response holds.
const CELL_LIMIT: usize = 500_000;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoreLayer {
    layer_id: String,
    #[serde(default)]
    column: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DistributeRequest {
    /// GeoJSON `FeatureCollection` of points or polygons.
    features: Value,
    /// Property with the value; 1 per feature without it.
    #[serde(default)]
    value: Option<String>,
    /// CRS of `features`; WGS84 when absent.
    #[serde(default)]
    crs: Option<String>,
    /// Points (WGS84) that receive the polygon values.
    #[serde(default)]
    targets: Option<Value>,
    #[serde(default)]
    target_weight: Option<String>,
    /// Cells of this resolution instead of points.
    #[serde(default)]
    resolution: Option<u8>,
    #[serde(default)]
    measure: Option<String>,
    /// Stores the cells as a column of a cell layer.
    #[serde(default)]
    store_layer: Option<StoreLayer>,
}

#[derive(Debug, Serialize)]
struct CellValue {
    cell: String,
    resolution: u8,
    weight: f64,
}

#[derive(Debug, Serialize)]
pub(crate) struct DistributeResponse {
    report: DistributeReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    points: Option<Vec<WeightedPoint>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cells: Option<Vec<CellValue>>,
}

/// `POST /v1/demand/distribute`. Works without a loaded dataset.
pub(crate) async fn distribute_handler(
    State(state): State<ApiState>,
    Query(query): Query<H3FormatQuery>,
    Json(payload): Json<DistributeRequest>,
) -> Result<Response, ApiError> {
    let dir = state.workspace.paths.cell_layers_dir.clone();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let mut features = geojson_features(&payload.features, &ReadOptions::default())?;
        if let Some(crs) = &payload.crs {
            reproject(&mut features, crs)?;
        }
        let targets = payload
            .targets
            .as_ref()
            .map(|targets| {
                let features = geojson_features(targets, &ReadOptions::default())?;
                targets_from_features(&features, payload.target_weight.as_deref())
            })
            .transpose()?;
        let measure = payload
            .measure
            .as_deref()
            .map(str::parse::<CellMeasure>)
            .transpose()?
            .unwrap_or_default();
        let resolution = payload.resolution.map(parse_resolution).transpose()?;
        if payload.store_layer.is_some() && resolution.is_none() {
            anyhow::bail!("store_layer needs a resolution");
        }
        let options = DistributeOptions {
            value_column: payload.value.as_deref(),
            targets: targets.as_deref(),
            resolution,
            measure,
        };
        let (result, report) = distribute(&features, &options)?;
        if let (Distributed::Cells(cells), Some(store)) = (&result, &payload.store_layer) {
            if cells.len() > CELL_LIMIT {
                anyhow::bail!("{} cells exceed the limit of {CELL_LIMIT}", cells.len());
            }
            let column = store
                .column
                .clone()
                .or_else(|| payload.value.clone())
                .unwrap_or_else(|| "weight".into());
            let rows = cells
                .iter()
                .map(|(cell, value)| (*cell, vec![Some(*value)]))
                .collect::<Vec<_>>();
            let _guard = LAYER_WRITES
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            store_layer(&dir, &store.layer_id, &[column], &rows)?;
        }
        Ok((result, report))
    })
    .await
    .map_err(|error| ApiError::internal(format!("distribution task failed: {error}")))?;
    let (result, report) = result.map_err(bad_request)?;
    let geojson = wants_geojson(query.format.as_deref());
    match result {
        Distributed::Points(points) if geojson => geojson_response(points_geojson(&points)),
        Distributed::Cells(cells) if geojson => {
            if cells.len() > CELL_LIMIT {
                return Err(ApiError::bad_request(format!(
                    "{} cells exceed the limit of {CELL_LIMIT}; use a coarser resolution",
                    cells.len()
                )));
            }
            geojson_response(cells_geojson(cells.iter().map(|(cell, weight)| {
                let mut properties = Map::new();
                properties.insert("weight".into(), json!(weight));
                (*cell, properties)
            })))
        }
        Distributed::Points(points) => Ok(Json(DistributeResponse {
            report,
            points: Some(points),
            cells: None,
        })
        .into_response()),
        Distributed::Cells(cells) => {
            if cells.len() > CELL_LIMIT {
                return Err(ApiError::bad_request(format!(
                    "{} cells exceed the limit of {CELL_LIMIT}; use a coarser resolution",
                    cells.len()
                )));
            }
            Ok(Json(DistributeResponse {
                report,
                points: None,
                cells: Some(
                    cells
                        .into_iter()
                        .map(|(cell, weight)| CellValue {
                            cell: cell.to_string(),
                            resolution: u8::from(cell.resolution()),
                            weight,
                        })
                        .collect(),
                ),
            })
            .into_response())
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::Json;
    use axum::extract::{Query, State};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use serde_json::json;

    use super::*;
    use crate::traffic::tests::{body, state};

    fn request(extra: Value) -> DistributeRequest {
        let mut payload = json!({
            "features": {"type": "FeatureCollection", "features": [
                {"type": "Feature", "properties": {"code": "A", "population": 1200},
                 "geometry": {"type": "Polygon", "coordinates": [[[6.55, 53.20], [6.57, 53.20], [6.57, 53.21], [6.55, 53.21], [6.55, 53.20]]]}},
                {"type": "Feature", "properties": {"code": "B", "population": 300},
                 "geometry": {"type": "Point", "coordinates": [6.60, 53.22]}}
            ]},
            "value": "population"
        });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(payload).unwrap()
    }

    #[tokio::test]
    async fn distributes_onto_cells_and_points_keeping_the_total() {
        let state = state();
        let query = |format: Option<&str>| {
            Query(H3FormatQuery {
                format: format.map(str::to_string),
            })
        };
        let cells = body(
            distribute_handler(
                State(state.clone()),
                query(None),
                Json(request(
                    json!({"resolution": 9, "store_layer": {"layer_id": "census"}}),
                )),
            )
            .await
            .unwrap(),
        )
        .await;
        let total = cells["cells"]
            .as_array()
            .unwrap()
            .iter()
            .map(|cell| cell["weight"].as_f64().unwrap())
            .sum::<f64>();
        assert!((total - 1500.0).abs() < 1e-6);
        assert_eq!(cells["report"]["source_total"], 1500.0);
        let layer = crate::h3::layers::load_layer(&state, "census").unwrap();
        assert_eq!(layer.columns, ["population"]);

        let targets = json!({"targets": {"type": "FeatureCollection", "features": [
            {"type": "Feature", "properties": {"floor": 3}, "geometry": {"type": "Point", "coordinates": [6.56, 53.205]}},
            {"type": "Feature", "properties": {"floor": 1}, "geometry": {"type": "Point", "coordinates": [6.565, 53.205]}}
        ]}, "target_weight": "floor"});
        let response = distribute_handler(
            State(state.clone()),
            query(Some("geojson")),
            Json(request(targets)),
        )
        .await
        .unwrap();
        let points = body(response).await;
        let weights = points["features"]
            .as_array()
            .unwrap()
            .iter()
            .map(|feature| feature["properties"]["weight"].as_f64().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(weights, [300.0, 900.0, 300.0]);

        let error = distribute_handler(
            State(state),
            query(None),
            Json(request(json!({"value": "inhabitants"}))),
        )
        .await
        .unwrap_err();
        assert_eq!(error.into_response().status(), StatusCode::BAD_REQUEST);
    }
}
