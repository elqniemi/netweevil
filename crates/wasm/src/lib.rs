//! The NetWeevil engine as a WebAssembly module for the browser app.
//!
//! The module is a WASI reactor built for `wasm32-wasip1`. It holds the same
//! router the HTTP server exposes and answers requests through
//! [`nw_call`], so every analysis, every option and the workspace setup flow
//! behave as they do in `netweevil api serve`. The host supplies the WASI
//! file calls (the browser app maps them to its private storage) and two
//! functions of its own in the `nw` import module.
//!
//! `scripts/build_web.sh --wasm64` builds the same code a second time for a
//! 64-bit memory. Pointers and sizes are then 64-bit in every function and
//! record of the interface (`web/src/engine/abi.ts`).
//!
//! The interface is plain C: byte buffers move through [`nw_alloc`] and
//! [`nw_free`], and a call returns a pointer to a [`Reply`] that the host
//! reads and then releases with [`nw_reply_free`].
//!
//! A panic or a failed allocation traps. The host treats a trap as the end
//! of that instance: it discards the instance and starts another.

pub mod clip;
mod feeds;
mod ops;
mod terrain;

use std::cell::RefCell;

use netweevil_api::{InProcessApi, JobProgress};
use serde_json::{Value, json};

#[cfg(target_family = "wasm")]
#[link(wasm_import_module = "nw")]
unsafe extern "C" {
    /// Receives one job progress report as UTF-8 JSON.
    fn progress(ptr: *const u8, len: usize);
}

thread_local! {
    static API: RefCell<Option<InProcessApi>> = const { RefCell::new(None) };
    /// The directories of the open workspace.
    static PATHS: RefCell<Option<netweevil_persist::WorkspacePaths>> = const { RefCell::new(None) };
}

/// What a call hands back. `body` and `meta` are owned by the module until
/// the host calls [`nw_reply_free`].
#[repr(C)]
pub struct Reply {
    status: u32,
    body_ptr: *mut u8,
    body_len: usize,
    body_cap: usize,
    /// JSON: `{"content_type": ..., "hints": {...}}`.
    meta_ptr: *mut u8,
    meta_len: usize,
    meta_cap: usize,
}

impl Reply {
    fn new(status: u16, body: Vec<u8>, meta: &Value) -> *mut Reply {
        let mut body = std::mem::ManuallyDrop::new(body);
        let mut meta = std::mem::ManuallyDrop::new(meta.to_string().into_bytes());
        Box::into_raw(Box::new(Reply {
            status: u32::from(status),
            body_ptr: body.as_mut_ptr(),
            body_len: body.len(),
            body_cap: body.capacity(),
            meta_ptr: meta.as_mut_ptr(),
            meta_len: meta.len(),
            meta_cap: meta.capacity(),
        }))
    }

    fn json(status: u16, value: &Value) -> *mut Reply {
        Self::new(
            status,
            value.to_string().into_bytes(),
            &json!({"content_type": "application/json"}),
        )
    }

    fn error(status: u16, message: impl std::fmt::Display) -> *mut Reply {
        Self::json(status, &json!({"error": message.to_string()}))
    }
}

/// Reserves `len` bytes for the host to fill. Returns null when the memory
/// cannot be had, which the host reports as an out-of-memory condition
/// without losing the instance.
#[unsafe(no_mangle)]
pub extern "C" fn nw_alloc(len: usize) -> *mut u8 {
    let mut buffer: Vec<u8> = Vec::new();
    if buffer.try_reserve_exact(len.max(1)).is_err() {
        return std::ptr::null_mut();
    }
    let mut buffer = std::mem::ManuallyDrop::new(buffer);
    buffer.as_mut_ptr()
}

/// Releases a buffer from [`nw_alloc`] that was not passed to a call.
///
/// # Safety
/// `ptr` must come from `nw_alloc(len)` and must not have been freed or
/// handed to [`nw_call`] or [`nw_op`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nw_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        drop(unsafe { Vec::from_raw_parts(ptr, 0, len.max(1)) });
    }
}

/// Takes ownership of a host-filled buffer.
unsafe fn take(ptr: *mut u8, len: usize) -> Vec<u8> {
    if ptr.is_null() {
        return Vec::new();
    }
    unsafe { Vec::from_raw_parts(ptr, len, len.max(1)) }
}

unsafe fn take_string(ptr: *mut u8, len: usize) -> String {
    String::from_utf8_lossy(&unsafe { take(ptr, len) }).into_owned()
}

fn forward_progress(report: &JobProgress<'_>) {
    host_progress(
        &json!({
            "job_id": report.job_id,
            "stage": report.stage,
            "message": report.message,
            "percent": report.percent,
        })
        .to_string(),
    );
}

/// Hands one progress line (JSON) to the host.
pub(crate) fn host_progress(line: &str) {
    #[cfg(target_family = "wasm")]
    unsafe {
        progress(line.as_ptr(), line.len());
    }
    #[cfg(not(target_family = "wasm"))]
    let _ = line;
}

/// Opens the workspace under `root` (a directory the host has mounted).
/// Returns a [`Reply`] with status 200, or the error.
///
/// # Safety
/// `root_ptr` must come from `nw_alloc(root_len)`; the call takes it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nw_open(root_ptr: *mut u8, root_len: usize) -> *mut Reply {
    let root = unsafe { take_string(root_ptr, root_len) };
    netweevil_api::set_job_progress_hook(forward_progress);
    let opened = netweevil_persist::WorkspacePaths::discover(&root).and_then(|paths| {
        PATHS.with(|slot| *slot.borrow_mut() = Some(paths.clone()));
        InProcessApi::open(paths)
    });
    match opened {
        Ok(api) => {
            API.with(|slot| *slot.borrow_mut() = Some(api));
            Reply::json(200, &json!({"version": env!("CARGO_PKG_VERSION")}))
        }
        Err(error) => Reply::error(500, format!("{error:#}")),
    }
}

fn call_api(
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> Result<netweevil_api::InProcessResponse, String> {
    API.with(|slot| {
        let slot = slot.borrow();
        let api = slot
            .as_ref()
            .ok_or_else(|| "the workspace is not open".to_string())?;
        api.call(method, path, content_type, body)
            .map_err(|error| format!("{error:#}"))
    })
}

/// Runs one API request: the same methods, paths, bodies and responses as
/// the HTTP API (`docs/api/openapi.yaml`).
///
/// # Safety
/// Every pointer must come from `nw_alloc` with the matching length; the
/// call takes all of them. A null pointer with length zero is an absent
/// value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nw_call(
    method_ptr: *mut u8,
    method_len: usize,
    path_ptr: *mut u8,
    path_len: usize,
    content_type_ptr: *mut u8,
    content_type_len: usize,
    body_ptr: *mut u8,
    body_len: usize,
) -> *mut Reply {
    let method = unsafe { take_string(method_ptr, method_len) };
    let path = unsafe { take_string(path_ptr, path_len) };
    let content_type = (!content_type_ptr.is_null())
        .then(|| unsafe { take_string(content_type_ptr, content_type_len) });
    let body = unsafe { take(body_ptr, body_len) };
    match call_api(&method, &path, content_type.as_deref(), body) {
        Ok(response) => {
            let hints: serde_json::Map<String, Value> = response
                .hints
                .into_iter()
                .map(|(name, value)| (name, Value::String(value)))
                .collect();
            Reply::new(
                response.status,
                response.body,
                &json!({"content_type": response.content_type, "hints": hints}),
            )
        }
        Err(message) => Reply::error(500, message),
    }
}

/// Runs an operation that the HTTP API does not have. `name` selects it and
/// `body` is its JSON request:
///
/// - `clip_pbf`: writes the part of an uploaded OpenStreetMap file inside a
///   rectangle as a new upload.
/// - `memory`: bytes of linear memory this instance holds.
/// - `traffic_import`, `traffic_synthesize`, `traffic_list`,
///   `traffic_delete`: historical traffic sets.
/// - `indoor_import`, `indoor_list`, `indoor_delete`: indoor sites.
/// - `demand_presets`, `demand_extract`: demand layers from OpenStreetMap
///   or Overture data.
/// - `report`: the report of a run as Markdown and HTML.
/// - `export_result`: a result as GeoPackage, Parquet, CSV or GeoJSON.
/// - `vrp_instance_read`, `vrp_instance_solve`: a VRPLIB or Solomon problem
///   file, solved on the distances the file defines. `vrp_plan_export`: the
///   plan of a vehicle routing reply as VROOM JSON, CSV or GeoJSON.
/// - `features_read`: the points and areas of a GeoPackage, GeoJSON, CSV or
///   GeoParquet file as GeoJSON in longitude and latitude.
/// - `terrain_info`, `terrain_tile`: the heights of the loaded dataset as
///   terrain. A tile is RGBA pixels in the Terrarium encoding; one without
///   heights answers 404.
/// - `storage`, `storage_clean`: what the workspace stores, and removal of
///   files that nothing refers to.
/// - `catalog_store`, `catalog_stored`, `feed_wanted`, `http_answer`,
///   `http_clear`, `feed_keys`, `feed_key_parts`, `feed_key_set`, `feed_key_remove`,
///   `live_start`, `live_due`, `live_deliver`, `live_release`: catalogue
///   feeds and live data with requests that the page makes (see
///   `feeds.rs`). `catalog_store`, `http_answer` and `live_deliver` take raw
///   bytes after a line of JSON.
///
/// # Safety
/// As for [`nw_call`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nw_op(
    name_ptr: *mut u8,
    name_len: usize,
    body_ptr: *mut u8,
    body_len: usize,
) -> *mut Reply {
    let name = unsafe { take_string(name_ptr, name_len) };
    let body = unsafe { take(body_ptr, body_len) };
    if name == "terrain_tile" {
        return match terrain_tile_op(&body) {
            Ok(pixels) => Reply::new(
                200,
                pixels,
                &json!({"content_type": "application/octet-stream"}),
            ),
            Err(error) => Reply::json(error.status, &error.body),
        };
    }
    let outcome = match name.as_str() {
        "clip_pbf" => clip_op(&body),
        "terrain_info" => terrain_info_op(),
        "memory" => Ok(json!({"linear_memory_bytes": linear_memory_bytes()})),
        "demand_presets" => Ok(ops::demand_presets()),
        "live_start" => with_api(|api| feeds::live_start(api, &body)),
        "live_due" => with_api(|api| Ok(feeds::live_due(api))),
        "live_release" => with_api(|api| feeds::live_release(api, &body)),
        "live_deliver" => workspace_paths()
            .and_then(|paths| with_api(|api| feeds::live_deliver(api, &paths, &body))),
        "http_clear" => Ok(feeds::http_clear()),
        other => workspace_op(other, &body),
    };
    match outcome {
        Ok(value) => Reply::json(200, &value),
        Err(error) => Reply::json(error.status, &error.body),
    }
}

fn workspace_paths() -> Result<netweevil_persist::WorkspacePaths, OpError> {
    PATHS
        .with(|slot| slot.borrow().clone())
        .ok_or_else(|| OpError::bad_request("the workspace is not open"))
}

fn with_api(work: impl FnOnce(&InProcessApi) -> Result<Value, OpError>) -> Result<Value, OpError> {
    API.with(|slot| {
        let slot = slot.borrow();
        let api = slot
            .as_ref()
            .ok_or_else(|| OpError::bad_request("the workspace is not open"))?;
        work(api)
    })
}

fn workspace_op(name: &str, body: &[u8]) -> Result<Value, OpError> {
    let paths = workspace_paths()?;
    match name {
        "catalog_store" => return feeds::catalog_store(&paths, body).map_err(OpError::from),
        "catalog_stored" => return Ok(feeds::catalog_stored(&paths)),
        "feed_wanted" => return feeds::feed_wanted(&paths, body),
        "http_answer" => return feeds::http_answer(&paths, body),
        "feed_keys" => return feeds::feed_keys(&paths).map_err(OpError::from),
        "feed_key_parts" => return feeds::feed_key_parts(&paths, body),
        "feed_key_set" => return feeds::feed_key_set(&paths, body),
        "feed_key_remove" => return feeds::feed_key_remove(&paths, body),
        _ => {}
    }
    let outcome = match name {
        "traffic_import" => ops::traffic_import(&paths, body),
        "traffic_synthesize" => ops::traffic_synthesize(&paths, body),
        "traffic_list" => ops::traffic_list(&paths),
        "traffic_delete" => ops::traffic_delete(&paths, body),
        "indoor_import" => ops::indoor_import(&paths, body),
        "indoor_list" => ops::indoor_list(&paths),
        "indoor_delete" => ops::indoor_delete(&paths, body),
        "demand_extract" => ops::demand_extract(&paths, body),
        "report" => ops::report(&paths, body),
        "export_result" => ops::export_result(&paths, body),
        "vrp_instance_read" => ops::vrp_instance_read(body),
        "vrp_instance_solve" => ops::vrp_instance_solve(body),
        "vrp_plan_export" => ops::vrp_plan_export(body),
        "features_read" => ops::features_read(&paths, body),
        "storage" => ops::storage(&paths),
        "storage_clean" => ops::storage_clean(&paths, body),
        other => {
            return Err(OpError::bad_request(format!("unknown operation '{other}'")));
        }
    };
    outcome.map_err(OpError::from)
}

fn loaded_heights() -> Result<netweevil_api::LoadedHeights, OpError> {
    API.with(|slot| {
        slot.borrow()
            .as_ref()
            .ok_or_else(|| OpError::bad_request("the workspace is not open"))?
            .loaded_heights()?
            .ok_or_else(|| OpError::bad_request("no dataset is loaded"))
    })
}

fn terrain_info_op() -> Result<Value, OpError> {
    let heights = loaded_heights()?;
    Ok(match &heights.sampler {
        Some(sampler) => terrain::describe(&heights.dataset_id, sampler, heights.lat),
        None => json!({"available": false, "dataset_id": heights.dataset_id}),
    })
}

fn terrain_tile_op(body: &[u8]) -> Result<Vec<u8>, OpError> {
    let request: terrain::TileRequest = serde_json::from_slice(body)
        .map_err(|error| OpError::bad_request(format!("invalid terrain tile request: {error}")))?;
    let heights = loaded_heights()?;
    let sampler = heights
        .sampler
        .ok_or_else(|| OpError::not_found("the dataset has no height file"))?;
    terrain::tile(&sampler, &request)?
        .ok_or_else(|| OpError::not_found("the height file does not cover this tile"))
}

#[derive(serde::Deserialize)]
struct ClipRequest {
    /// Upload name of the OpenStreetMap PBF file.
    source: String,
    /// Upload name the area is written to.
    output: String,
    /// West, south, east, north in degrees.
    bbox: clip::Bbox,
    /// Leave out ways that are not roads, paths, ferries or platforms.
    #[serde(default)]
    network_only: bool,
}

fn upload_name(name: &str) -> Result<&str, OpError> {
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
        return Err(OpError::bad_request(format!("'{name}' is not a file name")));
    }
    Ok(name)
}

fn clip_op(body: &[u8]) -> Result<Value, OpError> {
    let request: ClipRequest = serde_json::from_slice(body)
        .map_err(|error| OpError::bad_request(format!("invalid clip request: {error}")))?;
    let uploads = PATHS
        .with(|slot| {
            slot.borrow()
                .as_ref()
                .map(|paths| paths.uploads_dir.clone())
        })
        .ok_or_else(|| OpError::bad_request("the workspace is not open"))?;
    std::fs::create_dir_all(&uploads).map_err(|error| OpError::from(anyhow::Error::from(error)))?;
    let source = uploads.join(upload_name(&request.source)?);
    let output = uploads.join(upload_name(&request.output)?);
    let summary = clip::clip_pbf(
        &source,
        &output,
        request.bbox,
        request.network_only,
        &|message, percent| {
            host_progress(
                &json!({"stage": "Area", "message": message, "percent": percent}).to_string(),
            );
        },
    )?;
    Ok(json!(summary))
}

/// Releases a reply and its buffers.
///
/// # Safety
/// `reply` must come from this module and must not have been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nw_reply_free(reply: *mut Reply) {
    if reply.is_null() {
        return;
    }
    let reply = unsafe { Box::from_raw(reply) };
    drop(unsafe { Vec::from_raw_parts(reply.body_ptr, reply.body_len, reply.body_cap) });
    drop(unsafe { Vec::from_raw_parts(reply.meta_ptr, reply.meta_len, reply.meta_cap) });
}

fn linear_memory_bytes() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        core::arch::wasm32::memory_size(0) as u64 * 65_536
    }
    // The 64-bit memory instructions are not in stable Rust; the C library
    // of that build returns the end of the memory for `sbrk(0)`.
    #[cfg(target_arch = "wasm64")]
    {
        unsafe extern "C" {
            fn sbrk(increment: isize) -> *mut u8;
        }
        unsafe { sbrk(0) as u64 }
    }
    #[cfg(not(target_family = "wasm"))]
    {
        0
    }
}

/// A failed extra operation: an HTTP-like status and a JSON error body.
pub(crate) struct OpError {
    status: u16,
    body: Value,
}

impl OpError {
    pub(crate) fn bad_request(message: impl std::fmt::Display) -> Self {
        Self {
            status: 400,
            body: json!({"error": message.to_string()}),
        }
    }

    pub(crate) fn not_found(message: impl std::fmt::Display) -> Self {
        Self {
            status: 404,
            ..Self::bad_request(message)
        }
    }
}

impl From<anyhow::Error> for OpError {
    fn from(error: anyhow::Error) -> Self {
        Self::bad_request(format!("{error:#}"))
    }
}
