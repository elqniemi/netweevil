//! Every problem of a profile document, each with the path of the value it
//! concerns, so that an editor can show it at its field.
//! [`ProfileDocument::validate`] reports the first of the same problems.

use std::collections::BTreeSet;

use netweevil_core::{TopologyBundle, normalize_attribute_name};
use serde::Serialize;

use crate::components::parse_component_expression;
use crate::edge_cost::is_builtin_match_key;
use crate::schema::{FacilityConfig, FacilityCost, ProfileDocument, SlopeModelConfig, TagMatch};

/// Whether a problem stops the profile from being used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueSeverity {
    /// The profile is refused.
    Error,
    /// The profile is accepted, but part of it has no effect or does not
    /// work with the loaded dataset.
    Warning,
}

/// One problem of a profile document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileIssue {
    pub severity: IssueSeverity,
    /// Where the value is in the document, for example
    /// `speed_rules[2].speed_kph`. Empty for the document as a whole.
    pub path: String,
    pub message: String,
}

impl ProfileIssue {
    pub fn error(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: IssueSeverity::Error,
            path: path.into(),
            message: message.into(),
        }
    }

    pub fn warning(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: IssueSeverity::Warning,
            path: path.into(),
            message: message.into(),
        }
    }
}

impl ProfileDocument {
    /// Every rule of the schema that the document breaks, in the order of
    /// the document. A document without issues passes
    /// [`ProfileDocument::validate`].
    pub fn issues(&self) -> Vec<ProfileIssue> {
        let mut issues = Vec::new();
        let mut error = |path: String, message: String| {
            issues.push(ProfileIssue::error(path, message));
        };
        if self.profile.id.trim().is_empty() {
            error("profile.id".into(), "profile.id must not be empty".into());
        }
        if self.profile.defaults_pack.trim().is_empty() {
            error(
                "profile.defaults_pack".into(),
                "profile.defaults_pack must not be empty".into(),
            );
        }
        for (name, weight) in [
            ("distance_weight", self.cost.distance_weight),
            ("time_weight", self.cost.time_weight),
        ] {
            if weight < 0.0 {
                error(
                    format!("cost.{name}"),
                    "cost weights must be non-negative".into(),
                );
            }
        }
        for (index, rule) in self.speed_rules.iter().enumerate() {
            if rule.r#match.tags.is_empty() {
                error(
                    format!("speed_rules[{index}].match"),
                    format!("speed_rules[{index}] must contain at least one match tag"),
                );
            }
            if rule.speed_kph <= 0.0 {
                error(
                    format!("speed_rules[{index}].speed_kph"),
                    format!("speed_rules[{index}] speed_kph must be > 0"),
                );
            }
        }
        for (index, rule) in self.exclude_rules.iter().enumerate() {
            if rule.r#match.tags.is_empty() {
                error(
                    format!("exclude_rules[{index}].match"),
                    format!("exclude_rules[{index}] must contain at least one match tag"),
                );
            }
        }
        for (index, factor) in self.factors.iter().enumerate() {
            if factor.r#match.tags.is_empty() {
                error(
                    format!("factors[{index}].match"),
                    format!("factors[{index}] must contain at least one match tag"),
                );
            }
            if factor.speed_factor <= 0.0 {
                error(
                    format!("factors[{index}].speed_factor"),
                    format!("factors[{index}] speed_factor must be > 0"),
                );
            }
        }
        if let Some(slope_model) = &self.slope_model {
            slope_model_issues(slope_model, &mut error);
        }
        facility_issues(&self.facilities, &mut error);
        for (name, component) in &self.components {
            if name.trim().is_empty() {
                error(
                    "components".into(),
                    "component names must not be empty".into(),
                );
            }
            if component.expression.trim().is_empty() {
                error(
                    format!("components.{name}.expression"),
                    format!("component '{name}' must contain a non-empty expression"),
                );
            }
            if !component.weight.is_finite() || component.weight < 0.0 {
                error(
                    format!("components.{name}.weight"),
                    format!("component '{name}' weight must be finite and non-negative"),
                );
            }
        }
        for (path, value) in [
            ("temporal.max_wait_s", self.temporal.max_wait_s),
            (
                "preferences.destination_only_penalty_s",
                self.preferences.destination_only_penalty_s,
            ),
            (
                "preferences.border_crossing_penalty_s",
                self.preferences.border_crossing_penalty_s,
            ),
            (
                "preferences.border_crossing_time_s",
                self.preferences.border_crossing_time_s,
            ),
        ] {
            if !value.is_finite() || value < 0.0 {
                error(
                    path.into(),
                    format!("{path} must be finite and non-negative"),
                );
            }
        }
        if let Some(max_grade) = self.preferences.max_grade {
            let (uphill, downhill) = max_grade.limits();
            for (name, limit) in [("uphill", uphill), ("downhill", downhill)] {
                if limit.is_some_and(|limit| !limit.is_finite() || limit < 0.0) {
                    error(
                        "preferences.max_grade".into(),
                        format!(
                            "preferences.max_grade {name} limit must be finite and non-negative"
                        ),
                    );
                }
            }
        }
        if let Some(vehicle) = &self.vehicle {
            for (name, value) in [
                ("height_m", vehicle.height_m),
                ("width_m", vehicle.width_m),
                ("length_m", vehicle.length_m),
                ("weight_t", vehicle.weight_t),
                ("axle_load_t", vehicle.axle_load_t),
            ] {
                if value.is_some_and(|value| !(value.is_finite() && value > 0.0)) {
                    error(
                        format!("vehicle.{name}"),
                        format!("vehicle.{name} must be finite and > 0"),
                    );
                }
            }
        }
        issues
    }
}

fn slope_model_issues(model: &SlopeModelConfig, error: &mut impl FnMut(String, String)) {
    match model {
        SlopeModelConfig::Tobler {
            exponent,
            optimal_gradient,
            min_speed_factor,
            max_speed_factor,
        } => {
            if !exponent.is_finite() || *exponent <= 0.0 {
                error(
                    "slope_model.exponent".into(),
                    "slope_model.exponent must be finite and > 0".into(),
                );
            }
            if !optimal_gradient.is_finite() {
                error(
                    "slope_model.optimal_gradient".into(),
                    "slope_model.optimal_gradient must be finite".into(),
                );
            }
            let low = !min_speed_factor.is_finite() || *min_speed_factor <= 0.0;
            if low || !max_speed_factor.is_finite() || *max_speed_factor < *min_speed_factor {
                error(
                    format!(
                        "slope_model.{}_speed_factor",
                        if low { "min" } else { "max" }
                    ),
                    "slope_model speed-factor bounds must be finite, positive, and ordered".into(),
                );
            }
        }
        SlopeModelConfig::Piecewise { points } => {
            if points.is_empty() {
                error(
                    "slope_model.points".into(),
                    "piecewise slope_model must contain at least one point".into(),
                );
            }
            let mut previous = f64::NEG_INFINITY;
            for (index, point) in points.iter().enumerate() {
                let bad_gradient = !point.gradient.is_finite();
                if bad_gradient || !point.speed_factor.is_finite() || point.speed_factor <= 0.0 {
                    error(
                        format!(
                            "slope_model.points[{index}].{}",
                            if bad_gradient {
                                "gradient"
                            } else {
                                "speed_factor"
                            }
                        ),
                        format!(
                            "slope_model.points[{index}] must contain a finite gradient and a positive finite speed_factor"
                        ),
                    );
                }
                if point.gradient <= previous {
                    error(
                        format!("slope_model.points[{index}].gradient"),
                        "piecewise slope_model gradients must be strictly increasing".into(),
                    );
                }
                previous = point.gradient;
            }
        }
    }
}

fn facility_issues(facilities: &FacilityConfig, error: &mut impl FnMut(String, String)) {
    if !facilities.classes.is_empty() && facilities.attribute.trim().is_empty() {
        error(
            "facilities.attribute".into(),
            "facilities.attribute must not be empty when classes are configured".into(),
        );
    }
    for (class, cost) in &facilities.classes {
        if class.trim().is_empty() {
            error(
                "facilities.classes".into(),
                "facility class names must not be empty".into(),
            );
        }
        let mut field = |name: &str, broken: bool, rule: &str| {
            if broken {
                error(
                    format!("facilities.classes.{class}.{name}"),
                    format!("facility class '{class}' {name} {rule}"),
                );
            }
        };
        let not_positive = |value: f64| !value.is_finite() || value <= 0.0;
        let negative = |value: f64| !value.is_finite() || value < 0.0;
        const POSITIVE: &str = "must be finite and > 0";
        const NON_NEGATIVE: &str = "must be finite and non-negative";
        const NOT_EMPTY: &str = "must not be empty";
        match cost {
            FacilityCost::Stairs {
                vertical_speed_mps,
                boarding_penalty_s,
                burden_per_vertical_m,
                burden_component,
            } => {
                field(
                    "vertical_speed_mps",
                    not_positive(*vertical_speed_mps),
                    POSITIVE,
                );
                field(
                    "boarding_penalty_s",
                    negative(*boarding_penalty_s),
                    NON_NEGATIVE,
                );
                field(
                    "burden_per_vertical_m",
                    negative(*burden_per_vertical_m),
                    NON_NEGATIVE,
                );
                field(
                    "burden_component",
                    *burden_per_vertical_m > 0.0 && burden_component.trim().is_empty(),
                    NOT_EMPTY,
                );
            }
            FacilityCost::Escalator {
                conveyor_speed_mps,
                walking_speed_mps,
                boarding_penalty_s,
            }
            | FacilityCost::Travelator {
                conveyor_speed_mps,
                walking_speed_mps,
                boarding_penalty_s,
            } => {
                field(
                    "conveyor_speed_mps",
                    not_positive(*conveyor_speed_mps),
                    POSITIVE,
                );
                field(
                    "walking_speed_mps",
                    negative(*walking_speed_mps),
                    NON_NEGATIVE,
                );
                field(
                    "boarding_penalty_s",
                    negative(*boarding_penalty_s),
                    NON_NEGATIVE,
                );
            }
            FacilityCost::Lift {
                wait_s,
                vertical_speed_mps,
                wait_component,
            } => {
                field("wait_s", negative(*wait_s), NON_NEGATIVE);
                field(
                    "vertical_speed_mps",
                    not_positive(*vertical_speed_mps),
                    POSITIVE,
                );
                field(
                    "wait_component",
                    wait_component.trim().is_empty(),
                    NOT_EMPTY,
                );
            }
            FacilityCost::Ramp {
                speed_factor,
                boarding_penalty_s,
            } => {
                field("speed_factor", not_positive(*speed_factor), POSITIVE);
                field(
                    "boarding_penalty_s",
                    negative(*boarding_penalty_s),
                    NON_NEGATIVE,
                );
            }
        }
    }
}

/// The attribute names rules and expressions may use with a dataset besides
/// the built-in ones: the names and the semantic roles of its attribute
/// columns.
pub fn dataset_attribute_names(topology: &TopologyBundle) -> BTreeSet<String> {
    topology
        .feature_attributes
        .columns
        .iter()
        .flat_map(|column| {
            std::iter::once(column.definition.name.clone())
                .chain(column.definition.semantic_role.clone())
        })
        .collect()
}

/// [`ProfileDocument::issues`] plus what later steps refuse: component
/// expressions that do not parse, negative penalties (request-defined
/// profiles reject them) and, with the attribute names of a dataset,
/// attributes the dataset does not have. The last are warnings, because the
/// profile may be meant for another dataset.
pub fn check_profile(
    document: &ProfileDocument,
    dataset_attributes: Option<&BTreeSet<String>>,
) -> Vec<ProfileIssue> {
    let mut issues = document.issues();
    for (path, value) in [
        ("turns.left_penalty_s", document.turns.left_penalty_s),
        ("turns.right_penalty_s", document.turns.right_penalty_s),
        ("turns.uturn_penalty_s", document.turns.uturn_penalty_s),
        (
            "turns.traffic_signal_penalty_s",
            document.turns.traffic_signal_penalty_s,
        ),
        (
            "turns.roundabout_entry_penalty_s",
            document.turns.roundabout_entry_penalty_s,
        ),
        (
            "preferences.service_penalty_s",
            document.preferences.service_penalty_s,
        ),
        ("ferry.boarding_cost_s", document.ferry.boarding_cost_s),
    ] {
        if !value.is_finite() || value < 0.0 {
            issues.push(ProfileIssue::error(
                path,
                format!("{path} must be finite and non-negative"),
            ));
        }
    }

    let known = dataset_attributes.map(|names| {
        names
            .iter()
            .map(|name| normalize_attribute_name(name))
            .collect::<BTreeSet<_>>()
    });
    let missing = |key: &str| {
        !is_builtin_match_key(key)
            && known
                .as_ref()
                .is_some_and(|known| !known.contains(&normalize_attribute_name(key)))
    };
    let mut attribute = |path: String, key: &str| {
        if missing(key) {
            issues.push(ProfileIssue::warning(
                path,
                format!("the loaded dataset has no attribute '{key}'; the profile cannot be used with it"),
            ));
        }
    };
    let mut rules = |group: &str, index: usize, tags: &TagMatch| {
        for key in tags.tags.keys() {
            attribute(format!("{group}[{index}].match.{key}"), key);
        }
    };
    for (index, rule) in document.speed_rules.iter().enumerate() {
        rules("speed_rules", index, &rule.r#match);
    }
    for (index, rule) in document.exclude_rules.iter().enumerate() {
        rules("exclude_rules", index, &rule.r#match);
    }
    for (index, rule) in document.factors.iter().enumerate() {
        rules("factors", index, &rule.r#match);
    }
    if !document.facilities.classes.is_empty() && !document.facilities.attribute.trim().is_empty() {
        attribute(
            "facilities.attribute".into(),
            &document.facilities.attribute,
        );
    }
    let mut expressions = Vec::new();
    for (name, component) in &document.components {
        if component.expression.trim().is_empty() {
            continue;
        }
        let path = format!("components.{name}.expression");
        match parse_component_expression(&component.expression) {
            Ok(parsed) => {
                for key in parsed.attribute_keys() {
                    attribute(path.clone(), &key);
                }
            }
            Err(error) => expressions.push(ProfileIssue::error(path, format!("{error:#}"))),
        }
    }
    issues.extend(expressions);
    issues
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(extra: &str) -> ProfileDocument {
        serde_yaml::from_str(&format!(
            "profile: {{id: t, label: T, mode: car, defaults_pack: d}}\n{extra}"
        ))
        .expect("profile parses")
    }

    fn paths(issues: &[ProfileIssue]) -> Vec<&str> {
        issues.iter().map(|issue| issue.path.as_str()).collect()
    }

    #[test]
    fn reports_every_issue_with_its_path_and_validate_the_first() {
        let document = document(
            "cost: {time_weight: -1}\n\
             speed_rules:\n  - {match: {highway: primary}, speed_kph: 0}\n  - {match: {}, speed_kph: 5}\n\
             facilities: {classes: {lift: {kind: lift, wait_s: -1}}}\n\
             vehicle: {height_m: 0}\n",
        );
        let issues = document.issues();
        assert_eq!(
            paths(&issues),
            [
                "cost.time_weight",
                "speed_rules[0].speed_kph",
                "speed_rules[1].match",
                "facilities.classes.lift.wait_s",
                "vehicle.height_m",
            ]
        );
        assert_eq!(
            document.validate().unwrap_err().to_string(),
            issues[0].message
        );
        assert_eq!(
            issues[3].message,
            "facility class 'lift' wait_s must be finite and non-negative"
        );
    }

    #[test]
    fn vehicle_issues_match_the_vehicle_validation() {
        let document = document("vehicle: {axle_load_t: -2}\n");
        assert_eq!(
            document.validate().unwrap_err().to_string(),
            document.vehicle.unwrap().validate().unwrap_err()
        );
    }

    #[test]
    fn checks_expressions_penalties_and_dataset_attributes() {
        let document = document(
            "turns: {left_penalty_s: -1}\n\
             exclude_rules: [{match: {highway: steps, lit: 'no'}}]\n\
             components:\n  a: {expression: speed, weight: 1}\n  b: {expression: distance * (covered == yes)}\n",
        );
        assert!(document.validate().is_ok());
        let loaded = BTreeSet::from(["Covered".to_string()]);
        let issues = check_profile(&document, Some(&loaded));
        assert_eq!(
            paths(&issues),
            [
                "turns.left_penalty_s",
                "exclude_rules[0].match.lit",
                "components.a.expression",
            ]
        );
        assert_eq!(issues[1].severity, IssueSeverity::Warning);
        // Without a dataset there is nothing to compare attributes with.
        assert_eq!(check_profile(&document, None).len(), 2);
    }
}
