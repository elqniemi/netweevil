use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use netweevil_query::{AnalysisDiagnostic, analysis_failure};
use netweevil_scenario::ScenarioError;
use serde::Serialize;

#[derive(Debug, Serialize)]
struct ErrorResponse {
    error: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    diagnostics: Vec<AnalysisDiagnostic>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    detail: Option<ErrorDetail>,
}

/// What a client needs to act on an error of the scenario planner.
#[derive(Debug, Clone, Serialize)]
struct ErrorDetail {
    code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    engine: Option<netweevil_scenario::Engine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    change_kind: Option<&'static str>,
    /// The change of a network edit and the position of the operation in it,
    /// from 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    change_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation_id: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ApiError {
    status: StatusCode,
    message: String,
    diagnostics: Vec<AnalysisDiagnostic>,
    /// Boxed, so that the error stays small in every `Result` of a handler.
    detail: Option<Box<ErrorDetail>>,
}

impl From<ScenarioError> for ApiError {
    fn from(error: ScenarioError) -> Self {
        let (status, engine, change_kind) = match &error {
            ScenarioError::Invalid(_) | ScenarioError::Operation { .. } => {
                (StatusCode::BAD_REQUEST, None, None)
            }
            ScenarioError::NotFound(_) => (StatusCode::NOT_FOUND, None, None),
            ScenarioError::Conflict(_) | ScenarioError::ConflictingChanges(_) => {
                (StatusCode::CONFLICT, None, None)
            }
            ScenarioError::NotSupportedYet { engine, kind, .. } => {
                (StatusCode::NOT_IMPLEMENTED, Some(*engine), *kind)
            }
            ScenarioError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, None, None),
        };
        let (change_id, operation, operation_id) = match &error {
            ScenarioError::Operation {
                change,
                operation,
                id,
                ..
            } => (Some(change.clone()), Some(*operation), id.clone()),
            _ => (None, None, None),
        };
        Self {
            status,
            message: error.to_string(),
            diagnostics: Vec::new(),
            detail: Some(Box::new(ErrorDetail {
                code: error.code(),
                engine,
                change_kind,
                change_id,
                operation,
                operation_id,
            })),
        }
    }
}

impl ApiError {
    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
            diagnostics: Vec::new(),
            detail: None,
        }
    }

    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
            diagnostics: Vec::new(),
            detail: None,
        }
    }

    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: message.into(),
            diagnostics: Vec::new(),
            detail: None,
        }
    }

    pub(crate) fn unavailable(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: message.into(),
            diagnostics: Vec::new(),
            detail: None,
        }
    }

    pub(crate) fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
            diagnostics: Vec::new(),
            detail: None,
        }
    }

    /// HTTP status, message and diagnostics, for callers that do not answer
    /// over HTTP.
    pub(crate) fn into_parts(self) -> (StatusCode, String, Vec<AnalysisDiagnostic>) {
        (self.status, self.message, self.diagnostics)
    }

    pub(crate) fn from_execution_error(error: anyhow::Error) -> Self {
        if crate::progress::is_cancelled(&error) {
            Self::conflict(netweevil_core::progress::Cancelled.to_string())
        } else if let Some(unavailable) = crate::transit_feeds::unavailable(&error) {
            unavailable
        } else if let Some(failure) = analysis_failure(&error) {
            Self {
                status: StatusCode::BAD_REQUEST,
                message: failure.message.clone(),
                diagnostics: failure.diagnostics.clone(),
                detail: None,
            }
        } else {
            Self::bad_request(error.to_string())
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorResponse {
                error: self.message,
                diagnostics: self.diagnostics,
                detail: self.detail.map(|detail| *detail),
            }),
        )
            .into_response()
    }
}
