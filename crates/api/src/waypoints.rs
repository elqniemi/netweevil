use std::sync::Arc;

use axum::Json;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use netweevil_profile::ReturnGeometry;
use netweevil_query::WaypointRequest;
use serde_json::json;

use crate::dto::{AnalysisResponse, ExecutionContext, ProfiledRequest, ResponseFormatQuery};
use crate::error::ApiError;
use crate::geojson::{geojson_response, route_result_geojson, wants_geojson};
use crate::state::{ApiState, execute_inline_on_routing_worker, resolve_profile};

pub(crate) async fn waypoints_handler(
    State(state): State<ApiState>,
    Query(query): Query<ResponseFormatQuery>,
    Json(payload): Json<ProfiledRequest<WaypointRequest>>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let profile = resolve_profile(&runtime, payload.profile_id.as_deref())?;
    let engine = Arc::clone(&profile.engine);
    let service = ExecutionContext {
        dataset_id: runtime.dataset_manifest.dataset_id.0.clone(),
        profile_id: profile.document.profile.id.clone(),
        route_engine: "waypoint_dijkstra_with_turn_history".into(),
        batch_engine: if payload.request.optimize_order {
            "held_karp_or_iterated_local_search"
        } else {
            "input_order"
        }
        .into(),
        acceleration: "spatial_index+edge_phantoms+turn_automaton".into(),
    };
    let mut request = payload.request;
    crate::cost_model::inline_request_cost_model(&state, &mut request.temporal)?;
    if wants_geojson(&query) {
        request.returns.geometry = ReturnGeometry::Full;
    }
    let result =
        execute_inline_on_routing_worker(&runtime, move || engine.execute_waypoints(&request))
            .await
            .map_err(ApiError::from_execution_error)?;
    if wants_geojson(&query) {
        let mut features = Vec::new();
        for (leg_index, leg) in result.legs.iter().enumerate() {
            let collection = route_result_geojson(&runtime, &service, leg);
            if let Some(leg_features) = collection["features"].as_array() {
                for feature in leg_features {
                    let mut feature = feature.clone();
                    feature["properties"]["leg_index"] = json!(leg_index);
                    features.push(feature);
                }
            }
        }
        let mut collection = json!({
            "type": "FeatureCollection",
            "service": service,
            "route_id": result.route_id,
            "waypoint_order": result.waypoint_order,
            "optimization_method": result.optimization_method,
            "total_distance_m": result.total_distance_m,
            "total_travel_time_s": result.total_travel_time_s,
            "total_generalized_cost": result.total_generalized_cost,
            "features": features,
        });
        crate::cost_model::insert_money(
            &mut collection,
            result.money_start_fee,
            result.total_money,
        );
        return geojson_response(collection);
    }
    Ok(Json(AnalysisResponse { service, result }).into_response())
}
