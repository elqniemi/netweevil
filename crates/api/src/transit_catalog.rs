//! The feed catalogue over HTTP: search, one feed, and a job that downloads
//! and imports feeds. A request names feeds by catalogue id; it cannot give
//! an address or a key.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use anyhow::Context;
use axum::Json;
use axum::extract::{Path, Query, State};
use netweevil_feeds::{CatalogFeed, CatalogReference, FeedFilter, FeedKind, FeedLicense};
use netweevil_feedstore::clip::TransitClipRequest;
use netweevil_feedstore::{
    FeedImport, FeedStore, FetchOptions, ImportedFeed, LoadedCatalog, describe_failure,
    read_feed_manifests,
};
use netweevil_transit::{TransitFeedManifest, TransitTimetableLayout};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::ApiError;
use crate::jobs::spawn_job;
use crate::state::{ApiState, Workspace};
use crate::workspace::{JobStarted, register_transit_feed};

/// A job gets no more feeds than this.
const MAX_JOB_FEEDS: usize = 25;
const IMPORT_ENDPOINT: &str = "POST /v1/transit-catalog/import";

/// The answer for a feed that is not loaded. For a catalogue reference it
/// names the request that gets the feed: a route request never downloads.
pub(crate) fn unknown_feed(feed_id: &str) -> ApiError {
    ApiError::not_found(unknown_feed_message(feed_id))
}

pub(crate) fn unknown_feed_message(feed_id: &str) -> String {
    match CatalogReference::parse(feed_id) {
        None => format!("unknown transit feed '{feed_id}'"),
        Some(CatalogReference::Feed(id)) => format!(
            "transit feed 'catalog:{id}' is not loaded; download and import it with {IMPORT_ENDPOINT} and the body {}",
            json!({ "feeds": [id] })
        ),
        Some(CatalogReference::Region(region)) => format!(
            "no feed of 'catalog:{region}' is loaded; find them with GET /v1/transit-catalog?region={region}&usable=true and import them with {IMPORT_ENDPOINT}"
        ),
    }
}

type Stamp = Option<(SystemTime, u64)>;

/// The catalogue, read again only when its file changes.
fn cached_catalog(store: &FeedStore) -> anyhow::Result<Arc<LoadedCatalog>> {
    static CACHE: Mutex<Option<(PathBuf, Stamp, Arc<LoadedCatalog>)>> = Mutex::new(None);
    let path = store.catalog_path();
    let stamp = std::fs::metadata(&path)
        .ok()
        .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((known_path, known_stamp, catalog)) = cache.as_ref()
        && *known_path == path
        && *known_stamp == stamp
    {
        return Ok(Arc::clone(catalog));
    }
    let catalog = Arc::new(store.catalog()?);
    *cache = Some((path, stamp, Arc::clone(&catalog)));
    Ok(catalog)
}

pub(crate) async fn with_catalog<T: Send + 'static>(
    workspace: &Arc<Workspace>,
    work: impl FnOnce(&Workspace, &LoadedCatalog) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let workspace = Arc::clone(workspace);
    crate::rt::spawn_blocking(move || {
        let store = FeedStore::offline(&workspace.paths);
        let catalog =
            cached_catalog(&store).map_err(|error| ApiError::unavailable(format!("{error:#}")))?;
        work(&workspace, &catalog)
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CatalogQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    country: Option<String>,
    #[serde(default)]
    region: Option<String>,
    /// `west,south,east,north`
    #[serde(default)]
    bbox: Option<String>,
    #[serde(default)]
    realtime: bool,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    usable: bool,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: usize,
}

#[derive(Debug, Serialize)]
pub(crate) struct CatalogFeedSummary {
    id: String,
    region: String,
    name: String,
    kind: FeedKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    country: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
    /// The timetable can be downloaded and imported.
    usable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// The user needs a key of their own.
    needs_key: bool,
    /// Live data sources that the feed list uses.
    realtime_sources: usize,
    /// `unknown` when the catalogue does not have it.
    license: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    attribution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bbox: Option<[f64; 4]>,
    /// The mirror has a copy.
    mirrored: bool,
    /// Feeds of the workspace that came from this one.
    feed_ids: Vec<String>,
}

type StoredFeeds = HashMap<String, Vec<String>>;

fn stored_feeds(workspace: &Workspace) -> Result<StoredFeeds, ApiError> {
    let mut stored = StoredFeeds::new();
    for manifest in read_feed_manifests(&workspace.paths)
        .map_err(|error| ApiError::internal(format!("{error:#}")))?
    {
        if let Some(origin) = manifest.origin {
            stored
                .entry(origin.catalog_id)
                .or_default()
                .push(manifest.feed_id);
        }
    }
    Ok(stored)
}

fn summary(feed: &CatalogFeed, stored: &StoredFeeds) -> CatalogFeedSummary {
    CatalogFeedSummary {
        id: feed.id.clone(),
        region: feed.region.clone(),
        name: feed.name.clone(),
        kind: feed.kind,
        country: feed.country.clone(),
        provider: feed.provider.clone(),
        usable: feed.is_usable(),
        reason: feed.why_not_usable(),
        needs_key: feed.endpoint.auth.is_some(),
        realtime_sources: feed
            .realtime
            .iter()
            .filter(|source| source.is_usable())
            .count(),
        license: feed.license.summary(),
        attribution: feed.license.attribution(),
        bbox: feed.bbox,
        mirrored: feed.is_mirrored(),
        feed_ids: stored.get(&feed.id).cloned().unwrap_or_default(),
    }
}

pub(crate) async fn search_catalog(
    State(state): State<ApiState>,
    Query(query): Query<CatalogQuery>,
) -> Result<Json<Value>, ApiError> {
    let filter = FeedFilter {
        bbox: query
            .bbox
            .as_deref()
            .map(parse_bbox)
            .transpose()
            .map_err(ApiError::bad_request)?,
        kind: query
            .kind
            .as_deref()
            .map(|kind| {
                FeedKind::parse(kind)
                    .ok_or_else(|| ApiError::bad_request(format!("unknown feed kind '{kind}'")))
            })
            .transpose()?,
        text: query.q,
        country: query.country,
        region: query.region,
        realtime: query.realtime,
        usable: query.usable,
    };
    let (offset, limit) = (query.offset, query.limit.unwrap_or(100).clamp(1, 1000));
    with_catalog(&state.workspace, move |workspace, loaded| {
        let stored = stored_feeds(workspace)?;
        let found = loaded.catalog.search(&filter);
        let feeds = found
            .feeds
            .iter()
            .skip(offset)
            .take(limit)
            .map(|feed| summary(feed, &stored))
            .collect::<Vec<_>>();
        Ok(Json(json!({
            "revision": loaded.catalog.revision,
            "total": found.feeds.len(),
            "offset": offset,
            "unknown_extent": found.unknown_extent.len(),
            "feeds": feeds,
            "credits": netweevil_feeds::CATALOG_CREDITS,
        })))
    })
    .await
}

fn parse_bbox(raw: &str) -> Result<[f64; 4], String> {
    let invalid = || format!("bbox '{raw}' is not west,south,east,north");
    let numbers = raw
        .split(',')
        .map(|part| part.trim().parse::<f64>().ok().filter(|n| n.is_finite()))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(invalid)?;
    let bbox = <[f64; 4]>::try_from(numbers).map_err(|_| invalid())?;
    if bbox[0] > bbox[2] || bbox[1] > bbox[3] {
        return Err(invalid());
    }
    Ok(bbox)
}

pub(crate) async fn catalog_feed(
    State(state): State<ApiState>,
    Path((region, name)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    with_catalog(&state.workspace, move |workspace, loaded| {
        let feed = loaded
            .catalog
            .require_feed(&format!("{region}/{name}"))
            .map_err(|error| ApiError::not_found(error.to_string()))?;
        let record = FeedStore::offline(&workspace.paths).download_record(&feed.id);
        let mut detail = serde_json::to_value(summary(feed, &stored_feeds(workspace)?))
            .map_err(|error| ApiError::internal(error.to_string()))?;
        let realtime = feed
            .realtime
            .iter()
            .map(|source| {
                json!({
                    "url": source.endpoint.url,
                    "entities": source.entities,
                    "usable": source.is_usable(),
                    "reason": source.skip,
                    "needs_key": source.endpoint.auth.is_some(),
                    "license": license_json(&source.license),
                })
            })
            .collect::<Vec<_>>();
        let more = json!({
            "url": feed.endpoint.url,
            "key_help": feed.key_help(),
            "key_variable": feed
                .endpoint
                .auth
                .as_ref()
                .map(|_| netweevil_feeds::env_name(&feed.id, None)),
            "operators": feed.operators,
            "license_details": license_json(&feed.license),
            "options": feed.options,
            "realtime": realtime,
            "provenance": feed.provenance,
            "download": record,
            "revision": loaded.catalog.revision,
        });
        if let (Some(detail), Value::Object(more)) = (detail.as_object_mut(), more) {
            detail.extend(more.into_iter().filter(|(_, value)| !value.is_null()));
        }
        Ok(Json(detail))
    })
    .await
}

fn license_json(license: &FeedLicense) -> Value {
    if license.is_empty() {
        Value::Null
    } else {
        json!(license)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CatalogImportRequest {
    /// Catalogue ids, such as `fi/hsl`.
    feeds: Vec<String>,
    /// Id in the workspace, for one feed. Default: made from the catalogue
    /// id.
    #[serde(default)]
    name: Option<String>,
    /// First service date. Default: today.
    #[serde(default)]
    service_start: Option<String>,
    #[serde(default)]
    service_days: Option<u32>,
    #[serde(default)]
    timetable: TransitTimetableLayout,
    #[serde(default)]
    clip: Option<TransitClipRequest>,
    #[serde(default)]
    extend_calendar: bool,
    /// Keep the details that live data needs. Default: when the catalogue has
    /// live data for the feed.
    #[serde(default)]
    realtime_details: Option<bool>,
    /// Allow the copy of the Transitous project when the publisher fails.
    #[serde(default)]
    mirror: bool,
    /// Download again, also when the file is current.
    #[serde(default)]
    force: bool,
}

pub(crate) async fn import_catalog_feeds(
    State(state): State<ApiState>,
    Json(payload): Json<CatalogImportRequest>,
) -> Result<Json<JobStarted>, ApiError> {
    if payload.feeds.is_empty() || payload.feeds.len() > MAX_JOB_FEEDS {
        return Err(ApiError::bad_request(format!(
            "`feeds` needs 1 to {MAX_JOB_FEEDS} catalogue ids"
        )));
    }
    if payload.name.is_some() && payload.feeds.len() > 1 {
        return Err(ApiError::bad_request("`name` is for one feed"));
    }
    if payload.timetable == TransitTimetableLayout::Patterns
        && payload.realtime_details == Some(true)
    {
        return Err(ApiError::bad_request(
            "`realtime_details` is for the default timetable layout; `timetable: patterns` has no live data",
        ));
    }
    let store = FeedStore::online(&state.workspace.paths);
    if store.is_offline() {
        return Err(ApiError::unavailable(
            "this build of NetWeevil cannot download feeds",
        ));
    }
    let clip = payload.clip.clone().unwrap_or_default();
    clip.validate()
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let wanted = payload.feeds.clone();
    let mirror = payload.mirror;
    let (feeds, revision) = with_catalog(&state.workspace, move |_, loaded| {
        let mut feeds = Vec::<CatalogFeed>::new();
        for id in &wanted {
            let id = id.trim();
            let feed = loaded
                .catalog
                .require_feed(id.strip_prefix("catalog:").unwrap_or(id))
                .map_err(|error| ApiError::not_found(error.to_string()))?;
            if let Some(reason) = feed.why_not_usable()
                && !(mirror && feed.is_mirrored())
            {
                return Err(ApiError::bad_request(format!("{}: {reason}", feed.id)));
            }
            if !feeds.iter().any(|known| known.id == feed.id) {
                feeds.push(feed.clone());
            }
        }
        Ok((feeds, loaded.catalog.revision.clone()))
    })
    .await?;
    if let Some(name) = &payload.name {
        let other = store
            .manifest(name)
            .filter(|manifest| !is_from(manifest, &feeds[0].id));
        if other.is_some() {
            return Err(ApiError::conflict(format!(
                "transit feed '{name}' already exists and is another feed; choose another name or delete it first"
            )));
        }
    }
    let topology = clip.dataset.as_deref().and_then(|dataset_id| {
        let runtime = state.workspace.runtime()?;
        (runtime.active.dataset_id == dataset_id).then(|| Arc::clone(&runtime.topology))
    });
    if state.workspace.jobs.is_running("transit-import") {
        return Err(ApiError::conflict(
            "another transit import is still running",
        ));
    }
    let label = match feeds.as_slice() {
        [feed] => format!("Fetch and import catalog:{}", feed.id),
        feeds => format!("Fetch and import {} catalogue feeds", feeds.len()),
    };
    let import = FeedImport {
        name: payload.name,
        service_start: payload.service_start,
        service_days: payload.service_days,
        timetable: payload.timetable,
        clip,
        extend_calendar: payload.extend_calendar,
        realtime_details: payload.realtime_details,
    };
    let options = FetchOptions {
        out_dir: store.files_dir(),
        mirror,
        force: payload.force,
        progress: false,
    };
    let workspace = Arc::clone(&state.workspace);
    let job_id = spawn_job(
        Arc::clone(&state.workspace),
        "transit-import",
        &label,
        move |job| {
            let (mut done, mut failed) = (Vec::new(), Vec::new());
            for (index, feed) in feeds.iter().enumerate() {
                let percent = Some(index as f64 * 100.0 / feeds.len() as f64);
                job.progress(
                    "Download",
                    &format!("{} (licence: {})", feed.id, feed.license.summary()),
                    percent,
                );
                let run = || -> anyhow::Result<Value> {
                    let fetched = store
                        .fetch_feed(feed, &revision, &options)
                        .map_err(|error| {
                            anyhow::anyhow!(describe_failure(feed, &error, options.mirror))
                        })?;
                    job.progress("Import", &feed.id, percent);
                    let imported =
                        store.import_feed(feed, &fetched.record, &import, topology.as_deref())?;
                    let loaded = register_transit_feed(&workspace, &imported.manifest.feed_id)
                        .with_context(|| format!("loading '{}'", imported.manifest.feed_id))?;
                    let mut notes = fetched.notes;
                    notes.extend(imported.notes.iter().cloned());
                    Ok(imported_json(&imported, &notes, loaded))
                };
                match run() {
                    Ok(result) => done.push(result),
                    Err(error) => {
                        failed.push(json!({ "catalog_id": feed.id, "error": format!("{error:#}") }))
                    }
                }
            }
            if done.is_empty() {
                let errors = failed
                    .iter()
                    .map(|failure| {
                        format!(
                            "{}: {}",
                            failure["catalog_id"].as_str().unwrap_or_default(),
                            failure["error"].as_str().unwrap_or_default()
                        )
                    })
                    .collect::<Vec<_>>();
                anyhow::bail!(errors.join("\n"));
            }
            Ok(json!({ "feeds": done, "failed": failed }))
        },
    );
    Ok(Json(JobStarted { job_id }))
}

fn is_from(manifest: &TransitFeedManifest, catalog_id: &str) -> bool {
    let origin = manifest.origin.as_ref();
    origin.is_some_and(|origin| origin.catalog_id == catalog_id)
}

fn imported_json(imported: &ImportedFeed, notes: &[String], loaded: bool) -> Value {
    let manifest = &imported.manifest;
    let mut result = json!({
        "feed_id": manifest.feed_id,
        "service_start_date": manifest.service_start_date,
        "service_days": manifest.service_days,
        "stop_count": manifest.stop_count,
        "route_count": manifest.route_count,
        "trip_count": manifest.trip_count,
        "loaded": loaded,
        "origin": manifest.origin,
        "notes": notes,
        "rebuild": imported.rebuild,
    });
    if let Some(report) = &imported.clip {
        result["clip"] = json!(report);
    }
    result
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    use super::*;

    async fn call(api: &Router, method: &str, path: &str, body: Value) -> (u16, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = api.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    /// Search and detail read the embedded catalogue; a request that would
    /// need a download, an address or an unknown feed is refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_catalogue_is_searched_and_nothing_else_is_fetched() {
        let api = crate::router(crate::traffic::tests::state(), None);

        let path = "/v1/transit-catalog?country=FI&usable=true&limit=3";
        let (status, found) = call(&api, "GET", path, json!({})).await;
        assert_eq!(status, 200, "{found}");
        assert_eq!(found["feeds"].as_array().unwrap().len(), 3);
        assert!(found["total"].as_u64().unwrap() > 3);
        let (status, feed) = call(&api, "GET", "/v1/transit-catalog/feeds/fi/hsl", json!({})).await;
        assert_eq!(status, 200, "{feed}");
        assert_eq!(feed["id"], "fi/hsl");
        assert_eq!(feed["feed_ids"], json!([]));
        let (status, _) = call(&api, "GET", "/v1/transit-catalog?bbox=1,2,3", json!({})).await;
        assert_eq!(status, 400);

        let route = json!({
            "feed_id": "catalog:fi/hsl",
            "request": {
                "route_id": "route",
                "origin": {"id": "a", "lon": 24.9, "lat": 60.2},
                "destination": {"id": "b", "lon": 24.8, "lat": 60.2},
                "time": {"datetime": "2026-12-14T08:00:00+02:00"},
            },
        });
        let (status, error) = call(&api, "POST", "/v1/transit-route", route).await;
        assert_eq!(status, 404, "{error}");
        assert!(error.to_string().contains(IMPORT_ENDPOINT), "{error}");

        let import = "/v1/transit-catalog/import";
        for (body, expected) in [
            (json!({"feeds": []}), 400),
            (json!({"feeds": ["fi/no-such-feed"]}), 404),
            (json!({"feeds": ["https://example.org/gtfs.zip"]}), 404),
            (
                json!({"feeds": ["fi/hsl"], "url": "https://example.org"}),
                422,
            ),
            (json!({"feeds": ["fi/hsl", "fi/nysse"], "name": "x"}), 400),
        ] {
            let (status, answer) = call(&api, "POST", import, body.clone()).await;
            assert_eq!(status, expected, "{body}: {answer}");
        }
    }
}
