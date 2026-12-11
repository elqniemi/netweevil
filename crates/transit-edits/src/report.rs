//! What applying edits tells: the effect of each change, what did not match
//! the timetable, and where edits get in each other's way.

use netweevil_transit_network::AddedStopWalks;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// The change, or a part of it, was left out.
    Error,
    /// The change was applied, and the result may not be what was meant.
    Warning,
    /// Good to know.
    Info,
}

/// Something about an edit on this timetable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditIssue {
    pub severity: Severity,
    /// A fixed word for programs, as `unknown_route`.
    pub code: String,
    pub message: String,
    pub edit_id: String,
    /// The id of the change, or its place and operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_id: Option<String>,
}

/// Two edits of one stack change the same thing. The later one was applied to
/// the result of the earlier one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditConflict {
    pub code: String,
    pub message: String,
    /// The later edit and its change.
    pub edit_id: String,
    pub change: String,
    pub with_edit_id: String,
    pub feed_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_id: Option<String>,
    /// Runs that both edits change.
    #[serde(default)]
    pub run_count: u64,
}

/// The effect of one change. A run is one trip on one date of the service
/// window.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChangeEffect {
    pub edit_id: String,
    pub change: String,
    pub op: String,
    /// Runs that were there before and have other stops, times or names.
    pub changed_runs: u64,
    pub added_runs: u64,
    pub removed_runs: u64,
    /// Ids of the routes with a change, at most 50.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub route_ids: Vec<String>,
}

/// Which edit of the stack this was.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppliedEdit {
    pub edit_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// A feed is another import than the one the edit was stored for.
    #[serde(default)]
    pub base_changed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EditReport {
    /// The edits in the order of the stack, the lowest first.
    pub edits: Vec<AppliedEdit>,
    pub changes: Vec<ChangeEffect>,
    pub conflicts: Vec<EditConflict>,
    pub issues: Vec<EditIssue>,
}

impl EditReport {
    /// Whether every change was applied as it is.
    pub fn is_clean(&self) -> bool {
        self.conflicts.is_empty()
            && self
                .issues
                .iter()
                .all(|issue| issue.severity == Severity::Info)
    }

    /// The report without its details, for the result of a request.
    pub fn brief(&self) -> EditBrief {
        EditBrief {
            edits: self.edits.clone(),
            conflicts: self.conflicts.clone(),
            issues: self.issues.clone(),
        }
    }
}

impl EditBrief {
    /// What a person has to know of the edits, as one line each. Empty when
    /// they were applied as they are.
    pub fn notes(&self) -> Vec<String> {
        let conflicts = self
            .conflicts
            .iter()
            .map(|conflict| note(&conflict.edit_id, Some(&conflict.change), &conflict.message));
        let issues = self
            .issues
            .iter()
            .filter(|issue| issue.severity != Severity::Info);
        let issues =
            issues.map(|issue| note(&issue.edit_id, issue.change.as_deref(), &issue.message));
        conflicts.chain(issues).collect()
    }

    /// Reports that added stops have no transfers with a transfer profile:
    /// all of them for the reason of `walks`, or those without a way.
    pub fn report_walks(&mut self, walks: Result<Option<&AddedStopWalks>, String>) {
        let mut warn = |message, stop_id| {
            self.issues.push(EditIssue {
                severity: Severity::Warning,
                code: "no_transfer_walks".into(),
                message,
                edit_id: String::new(),
                change: None,
                feed_id: None,
                route_id: None,
                stop_id,
            });
        };
        match walks {
            Ok(walks) => {
                for stop_id in walks.map_or(&[][..], AddedStopWalks::cut_off) {
                    let message = format!(
                        "the new stop '{stop_id}' has no transfers: profile '{}' finds no way from its place to the stops around it",
                        walks.map_or("", AddedStopWalks::profile_id)
                    );
                    warn(message, Some(stop_id.clone()));
                }
            }
            Err(reason) => warn(
                format!("the stops that edits add have no transfers: {reason}"),
                None,
            ),
        }
    }
}

/// One line for a person. The edit of a request has no id.
fn note(edit_id: &str, change: Option<&str>, message: &str) -> String {
    match (edit_id, change) {
        ("", None) => message.to_owned(),
        ("", Some(change)) => format!("change '{change}': {message}"),
        (edit_id, None) => format!("edit '{edit_id}': {message}"),
        (edit_id, Some(change)) => format!("edit '{edit_id}', change '{change}': {message}"),
    }
}

/// The edits of a request in its result.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EditBrief {
    #[serde(rename = "applied")]
    pub edits: Vec<AppliedEdit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<EditConflict>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<EditIssue>,
}
