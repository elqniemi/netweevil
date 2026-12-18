//! Local Axum HTTP API exposing datasets, profiles, routing analyses, GTFS
//! transit queries, the GTFS scenario editor, the workspace setup flow, and
//! simulation control to local tools, the web console and the QGIS plugin.

// The server half (sockets, static files) is compiled out of wasm builds.
#![cfg_attr(target_family = "wasm", allow(unused_imports, dead_code))]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};
#[cfg(not(target_family = "wasm"))]
use axum::serve::ListenerExt;
use netweevil_persist::{WorkspacePaths, read_workspace_config, write_workspace_config};
#[cfg(not(target_family = "wasm"))]
use tokio::net::TcpListener;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use tracing::{info, warn};

mod api_docs;
mod arrow;
mod barebones;
mod console;
mod cost_model;
mod demand;
mod dto;
mod dynamic_profiles;
#[cfg(not(target_family = "wasm"))]
pub mod embed;
mod error;
mod expansion;
mod geojson;
mod gtfs_editor;
mod h3;
mod handlers;
mod height;
mod in_process;
mod indoor;
mod jobs;
mod large_json;
mod locate;
mod location_allocation;
mod mcp;
mod network;
mod planner;
mod points;
mod profile_check;
mod progress;
mod resilience;
mod rt;
mod simulation;
mod simulation_session;
mod state;
mod station_geometry;
mod terrain;
mod tiles;
mod trace_matching;
mod traffic;
mod transit;
mod transit_batch;
mod transit_catalog;
mod transit_directions;
mod transit_edits;
mod transit_feeds;
mod trip;
mod vrp;
mod waypoints;
mod workspace;

/// The `clip` object of a transit import.
pub use netweevil_feedstore::clip as transit_clip;

use state::{ApiState, Workspace, load_service_runtime};

pub use console::embedded_console_available;
pub use in_process::{
    InProcessApi, InProcessResponse, JobProgress, LoadedHeights, set_job_progress_hook,
};
pub use mcp::{McpServeOptions, serve_mcp_stdio};
pub use netweevil_mcp::McpConfig;
pub use planner::{EngineOnScenario, PlannerUpdate, check_planner_documents};
pub use state::ApiServeOptions;

/// Where the built web console is looked for when `--console-dir` is not
/// given and none is embedded in the binary.
pub fn discover_console_dir(workspace_root: &Path) -> Option<PathBuf> {
    let mut candidates = vec![workspace_root.join("frontend").join("dist")];
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("console"));
        candidates.push(dir.join("..").join("..").join("frontend").join("dist"));
    }
    candidates
        .into_iter()
        .find(|dir| dir.join("index.html").is_file())
}

#[cfg(not(target_family = "wasm"))]
pub async fn serve(paths: WorkspacePaths, options: ApiServeOptions) -> Result<()> {
    serve_with_mcp(paths, options, McpServeOptions::default()).await
}

/// Like [`serve`], with explicit settings for the MCP endpoint at `/mcp`.
#[cfg(not(target_family = "wasm"))]
pub async fn serve_with_mcp(
    paths: WorkspacePaths,
    options: ApiServeOptions,
    mcp: McpServeOptions,
) -> Result<()> {
    let explicit = options.explicit_selection();
    let selection = match explicit.clone() {
        Some(selection) => Some(selection),
        None => read_workspace_config(&paths).context("reading .netweevil/workspace.json")?,
    };
    let runtime = match selection.as_ref() {
        Some(selection) => Some(load_service_runtime(&paths, selection, None, |_| {})?),
        None => None,
    };
    if let Some(mut selection) = explicit {
        selection.updated_at = netweevil_persist::manifest::now_rfc3339().ok();
        write_workspace_config(&paths, &selection)?;
    }
    let console_dir = options.console_dir.clone().or_else(|| {
        if embedded_console_available() {
            None
        } else {
            discover_console_dir(&paths.root)
        }
    });

    let state = ApiState::new(Arc::new(Workspace::new(paths.clone(), runtime)));
    if let Some(interval_s) = options.transit_realtime {
        transit_feeds::start_polling(&state.workspace, std::time::Duration::from_secs(interval_s));
    }
    let app = router(state, console_dir.as_deref());
    let app = mcp::mount(app, &paths, options.bind, mcp);

    match selection.as_ref() {
        Some(selection) => info!(
            bind = %options.bind,
            dataset_id = %selection.dataset_id,
            default_profile = %selection.default_profile,
            "starting netweevil api"
        ),
        None => info!(
            bind = %options.bind,
            state_dir = %paths.state_dir.display(),
            "starting netweevil api in setup mode (no dataset loaded yet)"
        ),
    }
    match console_dir.as_ref() {
        Some(dir) => info!(console = %dir.display(), "serving web console at /"),
        None if embedded_console_available() => info!("serving the embedded web console at /"),
        None => warn!(
            "web console not found (build it with `pnpm build` in frontend/ or pass --console-dir); API only"
        ),
    }

    let listener = TcpListener::bind(options.bind)
        .await
        .with_context(|| format!("binding API listener on {}", options.bind))?;
    // Responses are written in one call; disabling Nagle keeps a reply from
    // waiting on the ACK of a previous one on keep-alive connections.
    let listener = listener.tap_io(|stream| {
        if let Err(error) = stream.set_nodelay(true) {
            warn!(%error, "could not set TCP_NODELAY");
        }
    });
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("running API server")
}

/// Body limit of the analyses that take lists of points. A service area of
/// 100,000 origins is about 6 MB of JSON, over the 2 MB that other routes
/// accept.
const POINT_LIST_BODY_LIMIT: usize = 256 * 1024 * 1024;

fn router(state: ApiState, console_dir: Option<&Path>) -> Router {
    use netweevil_scenario::compare::Analysis;
    use planner::planned;
    // Analyses of the planner follow their progress token themselves.
    let tracked = axum::middleware::from_fn_with_state(state.clone(), progress::track);
    let many =
        |analysis| planned(&state, analysis).layer(DefaultBodyLimit::max(POINT_LIST_BODY_LIMIT));
    let mut router = Router::new()
        .route("/healthz", get(handlers::healthz))
        .route("/readyz", get(handlers::readyz))
        .route("/v1/service", get(handlers::service_info))
        .route("/v1/terrain-sources", get(terrain::terrain_sources_handler))
        .route(
            "/v1/terrain/{source}/{version}/{z}/{x}/{tile}",
            get(terrain::terrain_tile_handler),
        )
        .route("/v1/profiles", get(handlers::list_profiles))
        .route("/v1/profiles/{profile_id}", get(handlers::get_profile))
        .route("/v1/route", planned(&state, Analysis::Route))
        .route(
            "/v1/route/barebones",
            planned(&state, Analysis::BarebonesRoute),
        )
        .route("/v1/route/barebones/batch", many(Analysis::BarebonesBatch))
        .route("/v1/directions", planned(&state, Analysis::Directions))
        .route("/v1/match", many(Analysis::Match))
        .route("/v1/locate", many(Analysis::Locate))
        .route(
            "/v1/location-allocation",
            many(Analysis::LocationAllocation),
        )
        .route("/v1/vrp", many(Analysis::Vrp))
        .route("/v1/expansion", planned(&state, Analysis::Expansion))
        .route("/v1/height", post(height::height_handler))
        .route("/v1/waypoints", planned(&state, Analysis::Waypoints))
        .route("/v1/trip", many(Analysis::Trip))
        .route("/v1/transit-route", planned(&state, Analysis::TransitRoute))
        .route("/v1/transit-batch", many(Analysis::TransitBatch))
        .route(
            "/v1/transit-directions",
            planned(&state, Analysis::TransitDirections),
        )
        .route(
            "/v1/transit-feeds/{feed_id}/station-geometry",
            post(station_geometry::station_geometry_handler),
        )
        .route(
            "/v1/transit-service-area",
            many(Analysis::TransitServiceArea),
        )
        .route("/v1/transit-realtime", get(transit_feeds::realtime_status))
        .route("/v1/transit-feed-sets", get(transit_feeds::list_feed_sets))
        .route(
            "/v1/transit-feed-sets/{set_id}",
            axum::routing::put(transit_feeds::put_feed_set).delete(transit_feeds::delete_feed_set),
        )
        .route("/v1/transit-edits", get(transit_edits::list_edits))
        .route(
            "/v1/transit-edits/{edit_id}",
            get(transit_edits::get_edit)
                .put(transit_edits::put_edit)
                .delete(transit_edits::delete_edit),
        )
        .route("/v1/transit-edits/apply/check", post(transit_edits::check))
        .route("/v1/transit-edits/apply/map", post(transit_edits::map))
        .route("/v1/transit-edits/apply/fleet", post(transit_edits::fleet))
        .route(
            "/v1/transit-edits/apply/export",
            post(transit_edits::export),
        )
        .route("/v1/transit-edits/apply/build", post(transit_edits::build))
        .route("/v1/transit-edits/convert/fill", post(transit_edits::fill))
        .route(
            "/v1/transit-edits/convert/compare",
            post(transit_edits::compare),
        )
        .route(
            "/v1/transit-edits/convert/scenario",
            post(transit_edits::from_scenario),
        )
        .route(
            "/v1/workspace/rail-tracks",
            post(transit_edits::build_tracks),
        )
        .route("/v1/transit-links", post(transit_feeds::stop_links))
        .route(
            "/v1/transit-links/corrections",
            get(transit_feeds::get_link_corrections).put(transit_feeds::put_link_corrections),
        )
        .route("/v1/od", many(Analysis::Od))
        .route("/v1/matrix", many(Analysis::Matrix))
        .route("/v1/accessibility", many(Analysis::Accessibility))
        .route("/v1/service-area", many(Analysis::ServiceArea))
        .route("/v1/traffic", get(traffic::traffic_status))
        .route(
            "/v1/traffic/live",
            post(traffic::post_live_traffic).delete(traffic::delete_live_traffic),
        )
        .route(
            "/v1/service-area-sequence",
            many(Analysis::ServiceAreaSequence),
        )
        .route("/v1/betweenness", many(Analysis::Betweenness))
        .route(
            "/v1/resilience/routes",
            post(resilience::routes_handler).layer::<_, std::convert::Infallible>(tracked.clone()),
        )
        .route(
            "/v1/resilience/bottlenecks",
            post(resilience::bottlenecks_handler)
                .layer::<_, std::convert::Infallible>(tracked.clone()),
        )
        .route(
            "/v1/resilience/structures",
            post(resilience::structures_handler)
                .layer::<_, std::convert::Infallible>(tracked.clone()),
        )
        .route(
            "/v1/resilience/closures",
            get(resilience::list_closures)
                .post(resilience::change_closures)
                .delete(resilience::clear_closures),
        )
        .route(
            "/v1/resilience/certainty",
            post(resilience::set_certainty).delete(resilience::clear_certainty),
        )
        .route(
            "/v1/scenario-batch",
            post(handlers::scenario_batch_handler)
                .layer::<_, std::convert::Infallible>(tracked.clone())
                .layer(DefaultBodyLimit::max(POINT_LIST_BODY_LIMIT)),
        )
        .route("/v1/h3/network", planned(&state, Analysis::H3Network))
        .route(
            "/v1/h3/aggregate",
            post(h3::h3_aggregate_handler).layer(tracked),
        )
        .route(
            "/v1/demand/distribute",
            post(demand::distribute_handler).layer(DefaultBodyLimit::max(256 * 1024 * 1024)),
        )
        .route(
            "/v1/h3/layers",
            get(h3::layers::list_layers)
                .post(h3::layers::write_layer)
                .layer(DefaultBodyLimit::max(256 * 1024 * 1024)),
        )
        .route(
            "/v1/h3/layers/{layer_id}",
            get(h3::layers::get_layer).delete(h3::layers::delete_layer),
        )
        .route(
            "/v1/h3/layers/{layer_id}/paint",
            post(h3::layers::paint_layer),
        )
        .route("/v1/h3/surge", planned(&state, Analysis::Surge))
        .route("/v1/dispatch", planned(&state, Analysis::Dispatch))
        .route("/v1/network/edges", planned(&state, Analysis::NetworkEdges))
        .route("/v1/tiles/{z}/{x}/{tile}", planned(&state, Analysis::Tiles))
        .route(
            "/v1/simulation",
            get(simulation::list_simulations).post(simulation::create_simulation),
        )
        .route(
            "/v1/simulation/run",
            planner::planned(&state, Analysis::Simulation),
        )
        .route(
            "/v1/simulation/{simulation_id}",
            get(simulation::get_simulation).delete(simulation::delete_simulation),
        )
        .route(
            "/v1/simulation/{simulation_id}/control",
            post(simulation::control_simulation),
        )
        .route(
            "/v1/simulation/{simulation_id}/frames",
            get(simulation::simulation_frames),
        )
        .route(
            "/v1/simulation/{simulation_id}/edges",
            get(simulation::simulation_edges),
        )
        .route(
            "/v1/simulation/{simulation_id}/temporal",
            get(simulation::simulation_temporal),
        )
        .route(
            "/v1/simulation/{simulation_id}/agents/{agent_id}",
            get(simulation::simulation_agent),
        )
        .route(
            "/v1/simulation/{simulation_id}/links",
            get(simulation::simulation_links),
        )
        .route(
            "/v1/simulation/{simulation_id}/export",
            get(simulation::simulation_export),
        )
        .route(
            "/v1/simulation/{simulation_id}/compare/{other_id}",
            get(simulation::simulation_compare),
        )
        .route(
            "/v1/simulation/{simulation_id}/counts",
            post(simulation::simulation_counts),
        )
        // Workspace setup: where data lives, uploads, imports, profiles, activation.
        .route("/v1/workspace", get(workspace::workspace_info))
        .route(
            "/v1/progress/{token}",
            get(progress::get_progress).delete(progress::cancel_progress),
        )
        .route(
            "/v1/points/read",
            post(points::read_points_handler)
                .layer(DefaultBodyLimit::max(points::POINT_FILE_BODY_LIMIT)),
        )
        .route("/v1/workspace/jobs", get(workspace::list_jobs))
        .route(
            "/v1/workspace/jobs/{job_id}",
            get(workspace::get_job).delete(workspace::cancel_job),
        )
        .route(
            "/v1/workspace/uploads",
            post(workspace::upload_file).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/v1/workspace/uploads/{name}",
            axum::routing::delete(workspace::delete_upload),
        )
        .route(
            "/v1/workspace/datasets/import",
            post(workspace::import_dataset_handler),
        )
        .route(
            "/v1/workspace/datasets/{dataset_id}",
            axum::routing::delete(workspace::delete_dataset),
        )
        .route(
            "/v1/workspace/datasets/{dataset_id}/update",
            post(workspace::update_dataset_handler),
        )
        .route(
            "/v1/workspace/datasets/{dataset_id}/states",
            get(workspace::list_dataset_states),
        )
        .route(
            "/v1/workspace/datasets/{dataset_id}/states/{state}/restore",
            post(workspace::restore_dataset_state_handler),
        )
        .route(
            "/v1/workspace/profile-templates",
            get(workspace::profile_templates),
        )
        .route(
            "/v1/workspace/profile-check",
            post(profile_check::profile_check_handler),
        )
        .route("/v1/workspace/profiles", post(workspace::create_profile))
        .route(
            "/v1/workspace/profiles/{name}",
            get(workspace::get_profile_file).delete(workspace::delete_profile_file),
        )
        .route(
            "/v1/workspace/transit/import",
            post(workspace::import_transit_handler),
        )
        .route(
            "/v1/workspace/transit-feeds/{feed_id}",
            axum::routing::delete(workspace::delete_transit_feed),
        )
        .route("/v1/transit-catalog", get(transit_catalog::search_catalog))
        .route(
            "/v1/transit-catalog/feeds/{region}/{name}",
            get(transit_catalog::catalog_feed),
        )
        .route(
            "/v1/transit-catalog/import",
            post(transit_catalog::import_catalog_feeds),
        )
        .route("/v1/workspace/activate", post(workspace::activate))
        .route("/v1/workspace/reload", post(workspace::reload))
        // GTFS editor: scenarios on top of a feed or from scratch.
        .route(
            "/v1/gtfs-editor/scenarios",
            get(gtfs_editor::list_scenarios).post(gtfs_editor::create_scenario),
        )
        .route(
            "/v1/gtfs-editor/scenarios/{scenario_id}",
            get(gtfs_editor::get_scenario)
                .put(gtfs_editor::update_scenario)
                .delete(gtfs_editor::delete_scenario),
        )
        .route(
            "/v1/gtfs-editor/scenarios/{scenario_id}/build",
            post(gtfs_editor::build_scenario),
        )
        .route(
            "/v1/gtfs-editor/scenarios/{scenario_id}/revert",
            post(gtfs_editor::revert_scenario),
        )
        .route(
            "/v1/gtfs-editor/scenarios/{scenario_id}/export",
            get(gtfs_editor::export_scenario),
        )
        .route(
            "/v1/transit-feeds/{feed_id}/bindings",
            get(transit::transit_bindings_handler),
        )
        .route(
            "/v1/transit-feeds/{feed_id}/stops",
            get(gtfs_editor::feed_stops),
        )
        .route(
            "/v1/transit-feeds/{feed_id}/routes",
            get(gtfs_editor::feed_routes),
        )
        .route(
            "/v1/transit-feeds/{feed_id}/patterns",
            get(gtfs_editor::feed_route_patterns),
        )
        .route("/v1/indoor/sites", get(indoor::list_sites))
        .route("/v1/indoor/sites/{site_id}", get(indoor::get_site))
        .route(
            "/v1/indoor/sites/{site_id}/geojson",
            get(indoor::site_geojson_handler),
        )
        .route("/v1/indoor/route", planned(&state, Analysis::IndoorRoute))
        .route(
            "/v1/door-to-door/route",
            planned(&state, Analysis::DoorToDoor),
        )
        .route(
            "/v1/arrow/matrix",
            planned(&state, Analysis::ArrowMatrix)
                .layer(DefaultBodyLimit::max(arrow::ARROW_BODY_LIMIT)),
        )
        .route(
            "/v1/arrow/routes",
            planned(&state, Analysis::ArrowRoutes)
                .layer(DefaultBodyLimit::max(arrow::ARROW_BODY_LIMIT)),
        )
        .route(
            "/v1/arrow/od",
            planned(&state, Analysis::ArrowOd)
                .layer(DefaultBodyLimit::max(arrow::ARROW_BODY_LIMIT)),
        )
        .route(
            "/v1/arrow/service-area",
            planned(&state, Analysis::ArrowServiceArea),
        )
        .route(
            "/v1/arrow/accessibility",
            planned(&state, Analysis::ArrowAccessibility)
                .layer(DefaultBodyLimit::max(arrow::ARROW_BODY_LIMIT)),
        )
        .route(
            "/v1/arrow/snap",
            planned(&state, Analysis::ArrowSnap)
                .layer(DefaultBodyLimit::max(arrow::ARROW_BODY_LIMIT)),
        )
        .route("/openapi.yaml", get(api_docs::openapi_yaml))
        .route("/docs", get(api_docs::swagger_ui))
        .route("/llms.txt", get(mcp::llms_txt))
        .route("/llms-full.txt", get(mcp::llms_full_txt));
    router = router.merge(planner::routes());
    router = console::attach_console(router, console_dir);
    router
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

#[cfg(not(target_family = "wasm"))]
async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
