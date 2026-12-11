//! Errors with a code that a client can act on.

use std::fmt;

use serde::Serialize;

/// The engines that can apply a share of a scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    Street,
    Transit,
    DoorToDoor,
    Indoor,
    Simulation,
    Siting,
    Fleet,
}

impl fmt::Display for Engine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Street => "street",
            Self::Transit => "transit",
            Self::DoorToDoor => "door to door",
            Self::Indoor => "indoor",
            Self::Simulation => "simulation",
            Self::Siting => "siting",
            Self::Fleet => "fleet",
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ScenarioError {
    /// A document or a request is wrong.
    Invalid(String),
    /// A document that a reference names does not exist.
    NotFound(String),
    /// Another person saved the document in between, or it is in use.
    Conflict(String),
    /// Changes set one property to different values and the request asked
    /// for an error.
    ConflictingChanges(String),
    /// The change or the engine is known, and nothing evaluates it yet.
    NotSupportedYet {
        engine: Engine,
        /// The kind of change; `None` when the engine takes no scenario.
        kind: Option<&'static str>,
        message: String,
    },
    /// An operation of a network edit cannot be applied.
    Operation {
        change: String,
        /// Position in the list of operations, from 1.
        operation: usize,
        id: Option<String>,
        message: String,
    },
    /// Reading or writing a document failed, or an engine could not be made.
    Internal(String),
}

pub type Result<T, E = ScenarioError> = std::result::Result<T, E>;

impl ScenarioError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    pub fn internal(error: impl fmt::Display) -> Self {
        Self::Internal(error.to_string())
    }

    pub fn not_supported(engine: Engine, kind: Option<&'static str>, why: &str) -> Self {
        let what = match kind {
            Some(kind) => format!("a '{kind}' change"),
            None => "a scenario".to_string(),
        };
        let why = if why.is_empty() {
            String::new()
        } else {
            format!(": {why}")
        };
        Self::NotSupportedYet {
            engine,
            kind,
            message: format!("{what} is not supported yet by the {engine} engine{why}"),
        }
    }

    /// Stable name of the error, the `code` member of API errors.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "invalid_scenario",
            Self::NotFound(_) => "scenario_not_found",
            Self::Conflict(_) => "version_conflict",
            Self::ConflictingChanges(_) => "conflicting_changes",
            Self::NotSupportedYet { .. } => "not_supported_yet",
            Self::Operation { .. } => "invalid_edit",
            Self::Internal(_) => "scenario_failed",
        }
    }

    /// Names the operation of a network edit that a mistake is in.
    pub fn at_operation(self, change: &str, operation: usize, id: Option<&str>) -> Self {
        match self {
            Self::Invalid(message) => Self::Operation {
                change: change.to_string(),
                operation,
                id: id.map(str::to_string),
                message: match id {
                    Some(id) => format!("operation {operation} ('{id}'): {message}"),
                    None => format!("operation {operation}: {message}"),
                },
            },
            other => other,
        }
    }

    /// Puts `context` before the message.
    pub fn within(self, context: impl fmt::Display) -> Self {
        let add = |message: String| format!("{context}: {message}");
        match self {
            Self::Invalid(message) => Self::Invalid(add(message)),
            Self::NotFound(message) => Self::NotFound(add(message)),
            Self::Conflict(message) => Self::Conflict(add(message)),
            Self::ConflictingChanges(message) => Self::ConflictingChanges(add(message)),
            Self::Internal(message) => Self::Internal(add(message)),
            Self::Operation {
                change,
                operation,
                id,
                message,
            } => Self::Operation {
                change,
                operation,
                id,
                message: add(message),
            },
            Self::NotSupportedYet {
                engine,
                kind,
                message,
            } => Self::NotSupportedYet {
                engine,
                kind,
                message: add(message),
            },
        }
    }
}

impl fmt::Display for ScenarioError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message)
            | Self::NotFound(message)
            | Self::Conflict(message)
            | Self::ConflictingChanges(message)
            | Self::Internal(message)
            | Self::Operation { message, .. }
            | Self::NotSupportedYet { message, .. } => formatter.write_str(message),
        }
    }
}

impl std::error::Error for ScenarioError {}
