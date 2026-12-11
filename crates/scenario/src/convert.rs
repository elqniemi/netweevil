//! Older documents as planner documents: overlays, scenario batches and
//! studies.

use netweevil_query::{
    ScenarioBatchRequest, ScenarioBatchSelector, ScenarioOverlay, rank_source_features,
};
use serde_json::{Value, json};

use crate::{
    AdjustChange, AttributeValues, Change, ChangeKind, CloseChange, DocumentInfo, ModeList,
    PLAN_SCHEMA, Plan, PlannedAnalysis, Result, SCENARIO_SCHEMA, Scenario, ScenarioError,
    ScheduleChange, Selector,
};

fn change(id: String, kind: ChangeKind) -> Value {
    Change {
        id: Some(id),
        note: None,
        when: None,
        kind,
    }
    .to_value()
}

fn close(selector: Selector) -> ChangeKind {
    ChangeKind::Close(CloseChange {
        selector,
        modes: ModeList::default(),
        except_modes: ModeList::default(),
    })
}

fn features(features: Vec<i64>) -> Selector {
    Selector {
        features,
        ..Default::default()
    }
}

/// Reads an overlay document (`features` with `force_closed`, `rules` and
/// `speed_factor`) as a scenario.
pub fn overlay_scenario(value: &Value) -> Result<Scenario> {
    let overlay = serde_json::from_value::<ScenarioOverlay>(value.clone())
        .map_err(|error| ScenarioError::invalid(format!("overlay: {error}")))?;
    Ok(scenario_of_overlay(&overlay))
}

pub fn scenario_of_overlay(overlay: &ScenarioOverlay) -> Scenario {
    let mut changes = Vec::new();
    let closed = overlay
        .features
        .iter()
        .filter(|feature| feature.force_closed)
        .map(|feature| feature.source_feature_id)
        .collect::<Vec<_>>();
    if !closed.is_empty() {
        changes.push(change("closed".into(), close(features(closed))));
    }
    for feature in overlay.features.iter().filter(|f| !f.force_closed) {
        let id = feature.source_feature_id;
        if feature.force_open || feature.replace_rules || !feature.rules.is_empty() {
            changes.push(change(
                format!("schedule-{id}"),
                ChangeKind::Schedule(ScheduleChange {
                    selector: features(vec![id]),
                    rules: if feature.force_open {
                        Vec::new()
                    } else {
                        feature.rules.clone()
                    },
                    replace: feature.replace_rules,
                    open: feature.force_open,
                }),
            ));
        }
        if let Some(factor) = feature.speed_factor {
            changes.push(change(
                format!("speed-{id}"),
                ChangeKind::Adjust(AdjustChange {
                    selector: features(vec![id]),
                    modes: ModeList::default(),
                    speed_factor: Some(factor.into()),
                    cost_factor: None,
                    add_time_s: None,
                    add_cost: None,
                }),
            ));
        }
    }
    Scenario {
        info: DocumentInfo {
            schema: SCENARIO_SCHEMA.into(),
            id: document_id(overlay.id.as_deref().unwrap_or("overlay")),
            ..Default::default()
        },
        changes,
        ..Default::default()
    }
}

/// An id made of the characters that ids may have.
pub fn document_id(raw: &str) -> String {
    let id = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect::<String>();
    let id = id.trim_start_matches('.');
    if id.is_empty() { "document" } else { id }.to_string()
}

/// A scenario batch as a plan: a scenario for each overlay and an analysis
/// for each request.
pub fn batch_plan(batch: &ScenarioBatchRequest, profile_id: Option<&str>) -> Result<Plan> {
    let mut scenarios = Vec::new();
    for case in &batch.scenarios {
        let mut scenario = match &case.selector {
            ScenarioBatchSelector::Overlay { overlay } => scenario_of_overlay(overlay),
            ScenarioBatchSelector::TopK { top_k } => {
                let closed = rank_source_features(&top_k.ranking, top_k.count)
                    .map_err(|error| ScenarioError::invalid(format!("{error:#}")))?;
                Scenario {
                    changes: vec![change("closed".into(), close(features(closed)))],
                    ..Default::default()
                }
            }
            ScenarioBatchSelector::Group { group } => Scenario {
                changes: vec![change(
                    "closed".into(),
                    close(Selector {
                        attributes: [(
                            group.attribute.clone(),
                            AttributeValues::One(group.value.clone()),
                        )]
                        .into(),
                        ..Default::default()
                    }),
                )],
                ..Default::default()
            },
        };
        scenario.info.schema = SCENARIO_SCHEMA.into();
        scenario.info.id = document_id(&case.id);
        scenarios.push(scenario.to_value());
    }

    // The batch time is the departure of requests that state none. A batch
    // knows no traffic and uses the exact time-dependent engine.
    let timed = |mut request: Value, pointer: &str| {
        let target = if pointer.is_empty() {
            Some(&mut request)
        } else {
            request.pointer_mut(pointer)
        };
        if let Some(Value::Object(target)) = target {
            let has_time = ["departure_time", "arrive_by"]
                .iter()
                .any(|name| target.get(*name).is_some_and(|time| !time.is_null()));
            if let (false, Some(departure)) = (has_time, &batch.departure_time) {
                target.insert("departure_time".into(), departure.clone().into());
            }
            if has_time || batch.departure_time.is_some() {
                target.insert("traffic".into(), "off".into());
            }
        }
        request
    };
    let mut analyses = Vec::new();
    let mut add = |analysis: &str, id: &str, request: Value| {
        let mut body = json!({ "request": request });
        if let Some(profile_id) = profile_id {
            body["profile_id"] = profile_id.into();
        }
        let count = analyses.len() + 1;
        analyses.push(PlannedAnalysis {
            id: format!("{count}-{}", document_id(&format!("{analysis}-{id}"))),
            analysis: analysis.into(),
            label: None,
            request: body,
        });
    };
    let json = |value: serde_json::Result<Value>| value.map_err(ScenarioError::internal);
    for request in &batch.routes {
        let body = timed(json(serde_json::to_value(request))?, "");
        add("route", &request.route_id, body);
    }
    for request in &batch.service_areas {
        let body = timed(json(serde_json::to_value(request))?, "");
        add("service-area", &request.analysis_id, body);
    }
    for (index, request) in batch.accessibility.iter().enumerate() {
        let body = timed(json(serde_json::to_value(request))?, "/origins");
        add("accessibility", &(index + 1).to_string(), body);
    }
    for request in &batch.od {
        let body = timed(json(serde_json::to_value(&request.request))?, "");
        add("od", &request.analysis_id, body);
    }
    for request in &batch.matrices {
        let body = json!({
            "origins": timed(json(serde_json::to_value(&request.origins))?, ""),
            "destinations": json(serde_json::to_value(&request.destinations))?,
        });
        add("matrix", &request.analysis_id, body);
    }
    for request in &batch.betweenness {
        let body = timed(json(serde_json::to_value(request))?, "");
        add("betweenness", &request.analysis_id, body);
    }
    Ok(Plan {
        info: DocumentInfo {
            schema: crate::PLAN_SCHEMA.into(),
            id: document_id(&batch.batch_id),
            ..Default::default()
        },
        scenarios,
        analyses,
        ..Default::default()
    })
}

/// One analysis of a study file, with its request files read.
pub struct StudyAnalysis {
    pub id: String,
    /// Name of the endpoint, see [`crate::compare::Analysis`].
    pub analysis: &'static str,
    pub profile_id: String,
    pub request: Value,
}

/// A study of `netweevil experiment run` as a plan. A study varies the
/// profile and the request, not the network, so the plan has analyses and
/// no scenario yet.
pub fn study_plan(id: &str, label: &str, analyses: Vec<StudyAnalysis>) -> Plan {
    Plan {
        info: DocumentInfo {
            schema: PLAN_SCHEMA.into(),
            id: document_id(id),
            label: Some(label.to_string()),
            ..Default::default()
        },
        analyses: analyses
            .into_iter()
            .map(|study| PlannedAnalysis {
                id: document_id(&study.id),
                analysis: study.analysis.into(),
                label: None,
                request: json!({ "profile_id": study.profile_id, "request": study.request }),
            })
            .collect(),
        ..Default::default()
    }
}
