//! `POST /v1/workspace/profile-check`: reports every problem of a profile
//! document without saving or compiling it, each with the path of the value
//! it concerns. The profile creators of the web console and the browser app
//! show them at their fields.

use axum::Json;
use axum::extract::State;
use netweevil_profile::{
    IssueSeverity, ProfileDocument, ProfileIssue, check_profile, dataset_attribute_names,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::state::ApiState;

#[derive(Debug, Deserialize)]
pub(crate) struct ProfileCheckRequest {
    yaml: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct ProfileCheckResponse {
    /// Whether the document has no issue of severity `error`.
    valid: bool,
    issues: Vec<CheckIssue>,
    /// The document with every default filled in; null when it does not parse.
    document: Option<ProfileDocument>,
    /// What the loaded dataset offers to rules; null in setup mode.
    dataset: Option<CheckDataset>,
}

#[derive(Debug, Serialize)]
struct CheckIssue {
    #[serde(flatten)]
    issue: ProfileIssue,
    /// Place in the YAML text, from 1, when the parser gives one.
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    column: Option<usize>,
}

#[derive(Debug, Serialize)]
struct CheckDataset {
    dataset_id: String,
    /// Attribute names rules may match besides the built-in keys.
    attributes: Vec<String>,
}

pub(crate) async fn profile_check_handler(
    State(state): State<ApiState>,
    Json(payload): Json<ProfileCheckRequest>,
) -> Json<ProfileCheckResponse> {
    let runtime = state.workspace.runtime();
    let attributes = runtime
        .as_ref()
        .map(|runtime| dataset_attribute_names(&runtime.topology));
    let dataset = runtime
        .as_ref()
        .zip(attributes.as_ref())
        .map(|(runtime, names)| CheckDataset {
            dataset_id: runtime.active.dataset_id.clone(),
            attributes: names.iter().cloned().collect(),
        });
    let (document, issues) = match serde_yaml::from_str::<ProfileDocument>(&payload.yaml) {
        Ok(document) => {
            let mut issues = check_profile(&document, attributes.as_ref());
            if let Ok(raw) = serde_yaml::from_str::<Value>(&payload.yaml)
                && let Ok(known) = serde_json::to_value(&document)
            {
                ignored_keys(&raw, &known, "", &mut issues);
            }
            let issues = issues
                .into_iter()
                .map(|issue| CheckIssue {
                    issue,
                    line: None,
                    column: None,
                })
                .collect();
            (Some(document), issues)
        }
        Err(error) => (None, vec![parse_issue(&error)]),
    };
    Json(ProfileCheckResponse {
        valid: !issues
            .iter()
            .any(|entry: &CheckIssue| entry.issue.severity == IssueSeverity::Error),
        issues,
        document,
        dataset,
    })
}

/// The parser writes `speed_rules[0].speed_kph: invalid type: ... at line 8
/// column 16`; the path and the place become fields of their own.
fn parse_issue(error: &serde_yaml::Error) -> CheckIssue {
    let location = error.location();
    let mut message = error.to_string();
    if let Some(index) = message.rfind(" at line ") {
        message.truncate(index);
    }
    let mut path = String::new();
    if let Some((head, rest)) = message.split_once(": ")
        && !head.is_empty()
        && head
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.[]-".contains(c))
    {
        path = head.to_string();
        message = rest.to_string();
    }
    if let Some(field) = message
        .strip_prefix("missing field `")
        .and_then(|rest| rest.strip_suffix('`'))
    {
        if !path.is_empty() {
            path.push('.');
        }
        path.push_str(field);
    }
    CheckIssue {
        issue: ProfileIssue::error(path, message),
        line: location.as_ref().map(|place| place.line()),
        column: location.as_ref().map(|place| place.column()),
    }
}

/// Keys of the text that the schema does not have. The parser skips them, so
/// a misspelled key silently has no effect.
fn ignored_keys(raw: &Value, known: &Value, path: &str, issues: &mut Vec<ProfileIssue>) {
    match (raw, known) {
        (Value::Object(raw), Value::Object(known)) => {
            for (key, value) in raw {
                let path = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                match known.get(key) {
                    Some(known) => ignored_keys(value, known, &path, issues),
                    None if value.is_null() => {}
                    None => issues.push(ProfileIssue::warning(
                        path,
                        format!("'{key}' is not a key of a profile here, so it has no effect"),
                    )),
                }
            }
        }
        (Value::Array(raw), Value::Array(known)) => {
            for (index, (value, known)) in raw.iter().zip(known).enumerate() {
                ignored_keys(value, known, &format!("{path}[{index}]"), issues);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "profile: {id: t, label: T, mode: car, defaults_pack: d}\n";

    #[test]
    fn parse_errors_name_the_field_and_the_line() {
        let error = serde_yaml::from_str::<ProfileDocument>(&format!(
            "{HEADER}turns:\n  left_penalty_s: soon\n"
        ))
        .unwrap_err();
        let found = parse_issue(&error);
        assert_eq!(found.issue.path, "turns.left_penalty_s");
        assert_eq!(found.line, Some(3));
        assert!(
            !found.issue.message.contains("line"),
            "{}",
            found.issue.message
        );

        let error =
            serde_yaml::from_str::<ProfileDocument>("profile: {id: t, mode: car}").unwrap_err();
        assert_eq!(parse_issue(&error).issue.path, "profile.label");
        let error = serde_yaml::from_str::<ProfileDocument>("cost: {}").unwrap_err();
        assert_eq!(parse_issue(&error).issue.path, "profile");
    }

    #[test]
    fn keys_without_effect_are_warnings() {
        let yaml = format!(
            "{HEADER}turns: {{left_penalty: 4}}\n\
             preferences: {{max_grade: null}}\n\
             factors: [{{match: {{surface: sand}}, speed_factor: 0.5, note: x}}]\nextra: 1\n"
        );
        let document: ProfileDocument = serde_yaml::from_str(&yaml).unwrap();
        let mut issues = Vec::new();
        ignored_keys(
            &serde_yaml::from_str(&yaml).unwrap(),
            &serde_json::to_value(&document).unwrap(),
            "",
            &mut issues,
        );
        let mut paths = issues
            .iter()
            .map(|issue| issue.path.as_str())
            .collect::<Vec<_>>();
        paths.sort_unstable();
        assert_eq!(paths, ["extra", "factors[0].note", "turns.left_penalty"]);
    }
}
