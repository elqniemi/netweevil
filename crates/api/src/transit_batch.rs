//! `POST /v1/transit-batch`: several transit journeys on one selection of
//! feeds, edits and live data. It is the form of `analyze transit-batch`
//! that a plan can run, and gives each journey as `/v1/transit-route` does.

use axum::Json;
use axum::extract::State;
use netweevil_transit::{TransitOutcome, TransitRouteRequest, TransitRouteResult};
use netweevil_transit_network::FeedSelection;
use serde::{Deserialize, Serialize};

use crate::dto::{TransitExecutionContext, TransitRouteExecutionRequest};
use crate::error::ApiError;
use crate::state::ApiState;
use crate::transit::transit_route_handler;

#[derive(Debug, Deserialize)]
pub(crate) struct TransitBatchExecutionRequest {
    #[serde(flatten)]
    feeds: FeedSelection,
    #[serde(default)]
    pedestrian_profile_id: Option<String>,
    #[serde(default)]
    access_profile_id: Option<String>,
    #[serde(default)]
    egress_profile_id: Option<String>,
    #[serde(default)]
    indoor: netweevil_site::DoorToDoorSettings,
    requests: Vec<TransitRouteRequest>,
}

#[derive(Debug, Serialize)]
pub(crate) struct TransitBatchResponse {
    /// The service block of the first journey that was routed.
    #[serde(skip_serializing_if = "Option::is_none")]
    service: Option<TransitExecutionContext>,
    result: TransitBatchResult,
}

#[derive(Debug, Serialize)]
struct TransitBatchResult {
    route_count: usize,
    scheduled_count: usize,
    unreachable_count: usize,
    failed_count: usize,
    items: Vec<TransitBatchItem>,
    failures: Vec<TransitBatchFailure>,
}

#[derive(Debug, Serialize)]
struct TransitBatchItem {
    /// From 1, in the order of `requests`.
    request_index: usize,
    route_id: String,
    result: TransitRouteResult,
}

#[derive(Debug, Serialize)]
struct TransitBatchFailure {
    request_index: usize,
    route_id: String,
    status: u16,
    error: String,
}

pub(crate) async fn transit_batch_handler(
    State(state): State<ApiState>,
    Json(payload): Json<TransitBatchExecutionRequest>,
) -> Result<Json<TransitBatchResponse>, ApiError> {
    if payload.requests.is_empty() {
        return Err(ApiError::bad_request("`requests` is empty"));
    }
    let mut result = TransitBatchResult {
        route_count: payload.requests.len(),
        scheduled_count: 0,
        unreachable_count: 0,
        failed_count: 0,
        items: Vec::new(),
        failures: Vec::new(),
    };
    let mut service = None;
    for (index, request) in payload.requests.into_iter().enumerate() {
        let route_id = request.route_id.clone();
        let one = TransitRouteExecutionRequest {
            feeds: payload.feeds.clone(),
            pedestrian_profile_id: payload.pedestrian_profile_id.clone(),
            access_profile_id: payload.access_profile_id.clone(),
            egress_profile_id: payload.egress_profile_id.clone(),
            indoor: payload.indoor.clone(),
            request,
        };
        match transit_route_handler(State(state.clone()), Json(one)).await {
            Ok(Json(answer)) => {
                match answer.result.outcome {
                    TransitOutcome::Scheduled => result.scheduled_count += 1,
                    TransitOutcome::Unreachable => result.unreachable_count += 1,
                }
                service.get_or_insert(answer.service);
                result.items.push(TransitBatchItem {
                    request_index: index + 1,
                    route_id,
                    result: answer.result,
                });
            }
            Err(error) => {
                let (status, message, _) = error.into_parts();
                // A feed or an edit that is not there fails every journey.
                if status.as_u16() == 404 {
                    return Err(ApiError::not_found(message));
                }
                result.failures.push(TransitBatchFailure {
                    request_index: index + 1,
                    route_id,
                    status: status.as_u16(),
                    error: message,
                });
            }
        }
    }
    result.failed_count = result.failures.len();
    Ok(Json(TransitBatchResponse { service, result }))
}
