//! `POST /v1/points/read`: the points of a GIS file, for a client that has
//! the file and cannot read its format itself (the web console).

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Query, State};
use netweevil_demand::{ReadOptions, read_points};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::ApiError;
use crate::state::ApiState;

/// Body limit of the route.
pub(crate) const POINT_FILE_BODY_LIMIT: usize = 256 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PointsReadQuery {
    /// Name of the file. Only its extension is used: it selects the format.
    filename: String,
    /// Layer (table) of a GeoPackage that has more than one.
    #[serde(default)]
    layer: Option<String>,
    /// Attribute with the ids of the points.
    #[serde(default)]
    id_column: Option<String>,
    /// CRS of the coordinates of a file that does not declare one.
    #[serde(default)]
    crs: Option<String>,
    /// `false` leaves the other attributes of the features out.
    #[serde(default)]
    properties: Option<bool>,
}

#[derive(Debug, Serialize)]
struct PointRow {
    id: String,
    lon: f64,
    lat: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    properties: Option<Map<String, Value>>,
}

#[derive(Debug, Serialize)]
pub(crate) struct PointsReadResponse {
    format: &'static str,
    count: usize,
    points: Vec<PointRow>,
    warnings: Vec<String>,
}

/// The extension of a file name, when it is plain enough to be part of the
/// name of a file of this server.
fn extension(filename: &str) -> Result<String, ApiError> {
    let extension = Path::new(filename)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let plain = !extension.is_empty()
        && extension.len() <= 16
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric());
    if !plain {
        return Err(ApiError::bad_request(format!(
            "'{filename}' has no file extension that names a format; use .geojson, .csv, .gpkg or .parquet"
        )));
    }
    Ok(extension)
}

static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

/// `POST /v1/points/read`. Works without a loaded dataset.
pub(crate) async fn read_points_handler(
    State(state): State<ApiState>,
    Query(query): Query<PointsReadQuery>,
    body: Bytes,
) -> Result<Json<PointsReadResponse>, ApiError> {
    let extension = extension(&query.filename)?;
    if body.is_empty() {
        return Err(ApiError::bad_request("the body has no file content"));
    }
    // The readers take a path (SQLite opens a GeoPackage by name), so the
    // bytes become a file for the time of the read.
    let directory = state.workspace.paths.state_dir.join("tmp");
    let name = format!(
        "points-{}-{}.{extension}",
        std::process::id(),
        NEXT_FILE.fetch_add(1, Ordering::Relaxed)
    );
    let options = ReadOptions {
        crs: query.crs,
        table: query.layer,
        id_column: query.id_column,
        ..ReadOptions::default()
    };
    let keep_properties = query.properties.unwrap_or(true);
    let path = directory.join(name);
    let stored = path.display().to_string();
    let read = crate::rt::spawn_blocking(move || -> anyhow::Result<_> {
        std::fs::create_dir_all(&directory)?;
        std::fs::write(&path, &body)?;
        drop(body);
        let file = read_points(&path, &options);
        let _ = std::fs::remove_file(&path);
        file
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?;
    // The reader names the file of this server in its messages; a client
    // knows the file by the name it gave.
    let file = read.map_err(|error| {
        let message = format!("{error:#}").replace(&stored, &query.filename);
        if message.contains(&query.filename) {
            ApiError::bad_request(message)
        } else {
            ApiError::bad_request(format!("{}: {message}", query.filename))
        }
    })?;
    let points = file
        .points
        .into_iter()
        .map(|point| PointRow {
            id: point.id,
            lon: point.lon,
            lat: point.lat,
            properties: keep_properties.then_some(point.properties),
        })
        .collect::<Vec<_>>();
    Ok(Json(PointsReadResponse {
        format: file.format.name(),
        count: points.len(),
        points,
        warnings: file.warnings,
    }))
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::post;
    use netweevil_persist::WorkspacePaths;
    use std::sync::Arc;
    use tower::ServiceExt;

    use super::*;
    use crate::state::Workspace;

    fn router() -> (Router, std::path::PathBuf) {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("netweevil-points-test-{unique}"));
        let paths = WorkspacePaths::discover(root).unwrap();
        let temporary = paths.state_dir.join("tmp");
        let state = ApiState::new(Arc::new(Workspace::new(paths, None)));
        let router = Router::new()
            .route("/v1/points/read", post(read_points_handler))
            .with_state(state);
        (router, temporary)
    }

    async fn read(router: &Router, query: &str, body: &'static str) -> (StatusCode, Value) {
        let request = Request::builder()
            .method("POST")
            .uri(format!("/v1/points/read?{query}"))
            .body(Body::from(body))
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    const STOPS: &str = r#"{"type":"FeatureCollection","features":[
        {"type":"Feature","properties":{"name":"north","code":7},
         "geometry":{"type":"Point","coordinates":[6.56,53.22]}},
        {"type":"Feature","properties":{"name":"park"},
         "geometry":{"type":"Polygon","coordinates":[[[6.0,53.0],[6.2,53.0],[6.2,53.2],[6.0,53.2],[6.0,53.0]]]}}
    ]}"#;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_geojson_body_gives_points_with_ids_and_warnings() {
        let (router, temporary) = router();
        let (status, body) = read(&router, "filename=stops.geojson&id_column=name", STOPS).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["format"], "geojson");
        assert_eq!(body["count"], 2);
        assert_eq!(body["points"][0]["id"], "north");
        assert_eq!(body["points"][0]["lon"], 6.56);
        assert_eq!(body["points"][0]["properties"]["code"], 7);
        assert_eq!(body["points"][1]["id"], "park");
        let centroid = body["points"][1]["lon"].as_f64().unwrap();
        assert!((centroid - 6.1).abs() < 1e-6, "{centroid}");
        assert_eq!(body["warnings"][0], "1 polygon was reduced to its centroid");
        // The file of the read is gone.
        assert_eq!(std::fs::read_dir(&temporary).unwrap().count(), 0);

        let (_, bare) = read(&router, "filename=stops.geojson&properties=false", STOPS).await;
        assert!(bare["points"][0].get("properties").is_none());
        assert_eq!(bare["points"][0]["id"], "0");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_projected_csv_is_transformed_and_errors_name_the_upload() {
        let (router, _) = router();
        let csv = "name,x,y\ngrote markt,233900,582000\n";
        let (status, body) =
            read(&router, "filename=p.csv&crs=EPSG:28992&id_column=name", csv).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (lon, lat) = (
            body["points"][0]["lon"].as_f64().unwrap(),
            body["points"][0]["lat"].as_f64().unwrap(),
        );
        assert!(
            (lon - 6.567).abs() < 0.01 && (lat - 53.219).abs() < 0.01,
            "{lon} {lat}"
        );

        let (status, body) = read(&router, "filename=p.csv", csv).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let error = body["error"].as_str().unwrap();
        assert!(error.starts_with("p.csv: "), "{error}");
        assert!(error.contains("--crs") || error.contains("CRS"), "{error}");
        assert!(!error.contains("netweevil-points-test"), "{error}");

        let (status, body) = read(&router, "filename=stops.shp", "x").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("ogr2ogr"));
        let (status, _) = read(&router, "filename=stops", "x").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}
