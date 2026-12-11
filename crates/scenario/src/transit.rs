//! The transit share of a scenario: timetable edits, feeds and fares.
//!
//! The transit engines take their timetable from the feeds and the edits
//! that a request names (`feed_id`, `feed_ids`, `feed_set`, `edits`), and
//! their fares from `fares`. So this share writes the request of each
//! scenario, as [`crate::DataChanges`] does for demand. The edits are
//! applied by the overlays of `netweevil-transit-edits`, which a host keeps
//! for each stack of edits: scenarios with equal edits share one, and all
//! share the base timetable. [`TransitChanges::of`] sorts the changes,
//! [`TransitChanges::apply`] makes the request of one analysis.

use std::collections::BTreeSet;

use netweevil_transit_network::{EditSource, EditUse};
use serde_json::{Map, Value, json};

use crate::compare::Analysis;
use crate::time::{parse_holidays, parse_moment};
use crate::{
    AppliedChange, ChangeKind, FeedsChange, ResolvedScenario, Result, ScenarioError, TransitChange,
};

/// What the transit share needs from the host.
pub trait TransitLookup {
    /// The feeds of a saved feed set.
    fn feeds_of_set(&self, set: &str) -> Result<Vec<String>>;
    /// The newest version of a stored timetable edit; `None` when there is
    /// none.
    fn edit_version(&self, edit_id: &str) -> Result<Option<u32>>;
    /// A GTFS editor scenario, or its id, as a timetable edit document.
    fn scenario_edit(&self, document: &Value) -> Result<Value>;
}

/// Answers for a host without feeds: no sets, no stored edits.
pub struct NoTransit;

impl TransitLookup for NoTransit {
    fn feeds_of_set(&self, set: &str) -> Result<Vec<String>> {
        Err(ScenarioError::invalid(format!("no feed set '{set}'")))
    }

    fn edit_version(&self, _: &str) -> Result<Option<u32>> {
        Ok(None)
    }

    fn scenario_edit(&self, _: &Value) -> Result<Value> {
        Err(ScenarioError::invalid("GTFS editor scenarios need the API"))
    }
}

/// The `transit` and `feeds` changes of a scenario, in order.
#[derive(Debug, Clone, Default)]
pub struct TransitChanges {
    changes: Vec<(String, ChangeKind)>,
    /// Changes outside their time limits at the moment `at`.
    pub inactive: Vec<String>,
}

/// The transit request of one scenario.
#[derive(Debug, Clone, Default)]
pub struct TransitShare {
    /// The changed body; `None` when no change belongs to the request.
    pub body: Option<Vec<u8>>,
    /// Equal keys give equal timetables, feeds and fares. Stored edits count
    /// with the version that a reference without one stands for now.
    pub key: String,
    /// The edits that the scenario adds, in the text or object form of
    /// `edits`, for the vehicle figures.
    pub edits: Vec<Value>,
    pub applied: Vec<AppliedChange>,
    pub not_applicable: Vec<String>,
    pub warnings: Vec<String>,
}

/// Where the feeds, edits and fares of an analysis are in its request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    /// At the top level, with the fares in `request.fares`.
    Route,
    /// At the top level, with the fares in each of `requests`.
    Batch,
    /// In each transit mode of `request.modes`, with the fares there.
    SitingModes,
}

impl Target {
    fn of(analysis: Analysis) -> Option<Self> {
        Some(match analysis {
            Analysis::TransitRoute | Analysis::TransitDirections | Analysis::TransitServiceArea => {
                Self::Route
            }
            Analysis::TransitBatch => Self::Batch,
            Analysis::LocationAllocation => Self::SitingModes,
            _ => return None,
        })
    }
}

impl TransitChanges {
    pub fn of(
        scenario: &ResolvedScenario,
        topology: &netweevil_core::TopologyBundle,
    ) -> Result<Self> {
        let mut result = Self::default();
        for resolved in &scenario.changes {
            let (origin, change) = (&resolved.origin, &resolved.change);
            if !matches!(change.kind, ChangeKind::Transit(_) | ChangeKind::Feeds(_)) {
                continue;
            }
            if let ChangeKind::Transit(transit) = &change.kind {
                check(origin, transit)?;
            }
            if let Some(when) = change.when.as_ref().filter(|when| !when.is_empty()) {
                // A timetable has its own days; this is for phases of a plan.
                let Some(at) = &scenario.at else {
                    return Err(ScenarioError::invalid(format!(
                        "change '{origin}': time limits on '{}' need a fixed moment: give the \
                         scenario 'at', or use the days and dates of the timetable edit",
                        change.kind.name()
                    )));
                };
                let moment = parse_moment(at, topology)?;
                if !when.holds_at(moment, &parse_holidays(&scenario.holidays)?)? {
                    result.inactive.push(origin.clone());
                    continue;
                }
            }
            result.changes.push((origin.clone(), change.kind.clone()));
        }
        Ok(result)
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// Makes the request of the scenario from `body`.
    pub fn apply(
        &self,
        analysis: Analysis,
        body: &[u8],
        lookup: &dyn TransitLookup,
    ) -> Result<TransitShare> {
        let mut share = TransitShare::default();
        if self.is_empty() {
            return Ok(share);
        }
        let all = || self.changes.iter().map(|(origin, _)| origin.clone());
        let target = Target::of(analysis);
        let request = target.and_then(|_| serde_json::from_slice::<Value>(body).ok());
        let (Some(target), Some(mut request)) = (target, request) else {
            share.not_applicable = all().collect();
            return Ok(share);
        };
        let Some(object) = request.as_object_mut() else {
            share.not_applicable = all().collect();
            return Ok(share);
        };
        let (edits, key) = self.stack(lookup)?;
        let changed = match target {
            Target::Route | Target::Batch => {
                self.select(object, lookup)?;
                add_edits(object, &edits);
                // A service area has no fares.
                let priced = analysis != Analysis::TransitServiceArea;
                if let Some(fares) = self.fares().filter(|_| priced) {
                    if target == Target::Route {
                        merge_fares(&mut object["request"], &fares);
                    } else if let Some(Value::Array(requests)) = object.get_mut("requests") {
                        requests.iter_mut().for_each(|r| merge_fares(r, &fares));
                    }
                }
                true
            }
            Target::SitingModes => {
                let modes = object
                    .get_mut("request")
                    .and_then(|request| request.get_mut("modes"))
                    .and_then(Value::as_array_mut);
                let mut found = false;
                for mode in modes.into_iter().flatten() {
                    if mode["type"] != "transit" {
                        continue;
                    }
                    let Some(mode) = mode.as_object_mut() else {
                        continue;
                    };
                    found = true;
                    self.select(mode, lookup)?;
                    add_edits(mode, &edits);
                    if let Some(fares) = self.fares() {
                        let mut wrapped = Value::Object(std::mem::take(mode));
                        merge_fares(&mut wrapped, &fares);
                        *mode = match wrapped {
                            Value::Object(mode) => mode,
                            _ => unreachable!("a mode stays an object"),
                        };
                    }
                }
                found
            }
        };
        if !changed {
            share.not_applicable = all().collect();
            return Ok(share);
        }
        for (origin, kind) in &self.changes {
            let fares_only = matches!(kind, ChangeKind::Transit(change)
                if change.fares.is_some() && change.edits.is_empty()
                    && change.operations.is_empty() && change.document.is_none());
            if fares_only && analysis == Analysis::TransitServiceArea {
                share.not_applicable.push(origin.clone());
            } else {
                share.applied.push(applied(origin, kind));
            }
        }
        share.key = key;
        share.edits = edits;
        share.body = Some(serde_json::to_vec(&request).map_err(ScenarioError::internal)?);
        Ok(share)
    }

    /// The edits of the scenario in their order, and the key of all changes.
    fn stack(&self, lookup: &dyn TransitLookup) -> Result<(Vec<Value>, String)> {
        let mut edits = Vec::new();
        let mut key = Vec::new();
        for (origin, kind) in &self.changes {
            let within = |error: ScenarioError| error.within(format!("change '{origin}'"));
            match kind {
                ChangeKind::Transit(change) => {
                    let mut pinned = Vec::new();
                    for entry in uses(change, lookup).map_err(within)? {
                        if let EditSource::Stored { edit_id, version } = &entry.source {
                            let version = match version {
                                Some(version) => Some(*version),
                                None => lookup.edit_version(edit_id).map_err(within)?,
                            };
                            pinned.push(json!([edit_id, version, entry.variant]));
                        } else {
                            pinned.push(form(&entry));
                        }
                        edits.push(form(&entry));
                    }
                    key.push(json!({"edits": pinned, "fares": change.fares}));
                }
                ChangeKind::Feeds(change) => {
                    key.push(serde_json::to_value(change).map_err(ScenarioError::internal)?);
                }
                _ => {}
            }
        }
        Ok((edits, Value::Array(key).to_string()))
    }

    /// The fare members of the scenario, later changes over earlier ones.
    fn fares(&self) -> Option<Map<String, Value>> {
        let mut merged = None::<Map<String, Value>>;
        for (_, kind) in &self.changes {
            if let ChangeKind::Transit(TransitChange {
                fares: Some(fares), ..
            }) = kind
            {
                merged.get_or_insert_default().extend(fares.clone());
            }
        }
        merged
    }

    /// Writes the feeds of the scenario into a request or a mode.
    fn select(&self, object: &mut Map<String, Value>, lookup: &dyn TransitLookup) -> Result<()> {
        let changes = self.changes.iter().filter_map(|(origin, kind)| match kind {
            ChangeKind::Feeds(change) => Some((origin, change)),
            _ => None,
        });
        let mut selection = None::<Selection>;
        for (origin, change) in changes {
            let current = match selection.take() {
                Some(selection) => selection,
                None => Selection::of(object)?,
            };
            selection = Some(
                current
                    .change(change, lookup)
                    .map_err(|error| error.within(format!("change '{origin}'")))?,
            );
        }
        if let Some(selection) = selection {
            selection.write(object);
        }
        Ok(())
    }
}

/// A change must say what it does.
fn check(origin: &str, change: &TransitChange) -> Result<()> {
    let wrong = |message: &str| ScenarioError::invalid(format!("change '{origin}': {message}"));
    if change.edits.is_empty()
        && change.operations.is_empty()
        && change.document.is_none()
        && change.fares.is_none()
    {
        return Err(wrong(
            "a 'transit' change needs 'edits', 'operations', 'document' or 'fares'",
        ));
    }
    if !change.operations.is_empty() && change.feed_id.is_none() {
        return Err(wrong("'operations' need 'feed_id'"));
    }
    if change.feed_id.is_some() && change.operations.is_empty() {
        return Err(wrong("'feed_id' goes with 'operations'"));
    }
    for entry in &change.edits {
        serde_json::from_value::<EditUse>(entry.clone())
            .map_err(|error| wrong(&format!("'edits': {error}")))?;
    }
    Ok(())
}

/// The edits of one change, with its variant where an edit names none.
fn uses(change: &TransitChange, lookup: &dyn TransitLookup) -> Result<Vec<EditUse>> {
    let mut found = Vec::new();
    for entry in &change.edits {
        let entry = serde_json::from_value::<EditUse>(entry.clone())
            .map_err(|error| ScenarioError::invalid(format!("'edits': {error}")))?;
        found.push(entry);
    }
    if let Some(document) = &change.document {
        found.push(EditUse::inline(lookup.scenario_edit(document)?, None));
    }
    if let (Some(feed_id), false) = (&change.feed_id, change.operations.is_empty()) {
        let edit = json!({
            "schema_version": 1,
            "base": {"feed_ids": [feed_id]},
            "changes": change.operations,
        });
        found.push(EditUse::inline(edit, None));
    }
    for entry in &mut found {
        if entry.variant.is_none() {
            entry.variant.clone_from(&change.variant);
        }
    }
    Ok(found)
}

/// The form of an edit in `edits`: text for a stored one, an object for an
/// inline one.
fn form(entry: &EditUse) -> Value {
    match &entry.source {
        EditSource::Stored { edit_id, version } => {
            let mut text = edit_id.clone();
            if let Some(version) = version {
                text.push_str(&format!("@{version}"));
            }
            if let Some(variant) = &entry.variant {
                text.push(':');
                text.push_str(variant);
            }
            Value::String(text)
        }
        EditSource::Inline(edit) => {
            let mut object = Map::new();
            object.insert("edit".into(), (**edit).clone());
            if let Some(variant) = &entry.variant {
                object.insert("variant".into(), variant.clone().into());
            }
            Value::Object(object)
        }
    }
}

fn add_edits(object: &mut Map<String, Value>, edits: &[Value]) {
    if edits.is_empty() {
        return;
    }
    match object.get_mut("edits") {
        Some(Value::Array(present)) => present.extend(edits.iter().cloned()),
        _ => {
            object.insert("edits".into(), Value::Array(edits.to_vec()));
        }
    }
}

/// Members of `fares` replace those of the fare model at `holder.fares`.
fn merge_fares(holder: &mut Value, fares: &Map<String, Value>) {
    let Some(holder) = holder.as_object_mut() else {
        return;
    };
    match holder.get_mut("fares") {
        Some(Value::Object(present)) => present.extend(fares.clone()),
        _ => {
            holder.insert("fares".into(), Value::Object(fares.clone()));
        }
    }
}

fn applied(origin: &str, kind: &ChangeKind) -> AppliedChange {
    let data = match kind {
        ChangeKind::Transit(change) => {
            let mut data = change
                .edits
                .iter()
                .map(|entry| match entry {
                    Value::String(text) => text.clone(),
                    Value::Object(object) => match object.get("edit_id") {
                        Some(Value::String(id)) => id.clone(),
                        _ => "inline edit".into(),
                    },
                    _ => String::new(),
                })
                .collect::<Vec<_>>();
            if change.document.is_some() {
                data.push("GTFS editor scenario".into());
            }
            if let Some(feed_id) = &change.feed_id {
                data.push(feed_id.clone());
            }
            if change.fares.is_some() {
                data.push("fares".into());
            }
            data
        }
        ChangeKind::Feeds(change) => {
            let mut data = change
                .add
                .iter()
                .map(|f| format!("+{f}"))
                .collect::<Vec<_>>();
            data.extend(change.remove.iter().map(|f| format!("-{f}")));
            data.extend(change.replace.iter().flatten().cloned());
            data.extend(change.feed_set.iter().map(|set| format!("set {set}")));
            data
        }
        _ => Vec::new(),
    };
    AppliedChange {
        change: origin.to_string(),
        kind: kind.name(),
        edges: 0,
        turns: 0,
        items: data.len(),
        data,
    }
}

/// The feeds of a request.
enum Selection {
    /// Nothing named: the feeds of the edits.
    None,
    Set(String),
    Feeds(Vec<String>),
}

impl Selection {
    fn of(object: &Map<String, Value>) -> Result<Self> {
        let text = |name: &str| object.get(name).and_then(Value::as_str);
        let list = object
            .get("feed_ids")
            .and_then(Value::as_array)
            .filter(|list| !list.is_empty());
        if let Some(list) = list {
            let feeds = list
                .iter()
                .map(|feed| {
                    feed.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| ScenarioError::invalid("'feed_ids' holds texts"))
                })
                .collect::<Result<Vec<_>>>()?;
            return Ok(Self::Feeds(feeds));
        }
        Ok(match (text("feed_id"), text("feed_set")) {
            (Some(feed), _) => Self::Feeds(vec![feed.to_string()]),
            (None, Some(set)) => Self::Set(set.to_string()),
            (None, None) => Self::None,
        })
    }

    fn change(self, change: &FeedsChange, lookup: &dyn TransitLookup) -> Result<Self> {
        let mut selection = self;
        if let Some(set) = &change.feed_set {
            selection = Self::Set(set.clone());
        }
        if let Some(feeds) = &change.replace {
            selection = Self::Feeds(feeds.clone());
        }
        if change.add.is_empty() && change.remove.is_empty() {
            return Ok(selection);
        }
        let mut feeds = match selection {
            Self::None => Vec::new(),
            Self::Set(set) => lookup.feeds_of_set(&set)?,
            Self::Feeds(feeds) => feeds,
        };
        let removed = change.remove.iter().collect::<BTreeSet<_>>();
        feeds.retain(|feed| !removed.contains(feed));
        for feed in &change.add {
            if !feeds.contains(feed) {
                feeds.push(feed.clone());
            }
        }
        if feeds.is_empty() {
            return Err(ScenarioError::invalid(
                "the 'feeds' change leaves no feed in the request",
            ));
        }
        Ok(Self::Feeds(feeds))
    }

    fn write(self, object: &mut Map<String, Value>) {
        for name in ["feed_id", "feed_ids", "feed_set"] {
            object.remove(name);
        }
        match self {
            Self::None => {}
            Self::Set(set) => {
                object.insert("feed_set".into(), set.into());
            }
            // One feed keeps the path of a request with one feed.
            Self::Feeds(mut feeds) if feeds.len() == 1 => {
                object.insert("feed_id".into(), feeds.remove(0).into());
            }
            Self::Feeds(feeds) => {
                object.insert("feed_ids".into(), feeds.into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, ResolvedChange};

    struct Lookup;

    impl TransitLookup for Lookup {
        fn feeds_of_set(&self, _: &str) -> Result<Vec<String>> {
            Ok(vec!["a".into(), "b".into()])
        }
        fn edit_version(&self, _: &str) -> Result<Option<u32>> {
            Ok(Some(3))
        }
        fn scenario_edit(&self, _: &Value) -> Result<Value> {
            Ok(json!({"schema_version": 1, "changes": []}))
        }
    }

    fn scenario(changes: &[Value]) -> ResolvedScenario {
        ResolvedScenario {
            id: "s".into(),
            changes: changes
                .iter()
                .map(|change| ResolvedChange {
                    origin: "s/1".into(),
                    change: Change::from_value(change).unwrap(),
                })
                .collect(),
            ..Default::default()
        }
    }

    fn apply(changes: &[Value], analysis: Analysis, body: Value) -> TransitShare {
        use netweevil_query::testing::{edge, topology};
        let topology = topology(&[(6.5, 53.2), (6.51, 53.2)], &[edge(0, 0, 1, 7, 668)]);
        let changes = TransitChanges::of(&scenario(changes), &topology).unwrap();
        changes
            .apply(analysis, body.to_string().as_bytes(), &Lookup)
            .unwrap()
    }

    #[test]
    fn edits_go_on_top_of_the_request_and_pin_their_version() {
        let share = apply(
            &[json!({"kind": "transit", "edits": ["line", "other:b"], "variant": "a"})],
            Analysis::TransitRoute,
            json!({"feed_id": "f", "edits": ["base"], "request": {}}),
        );
        let body = serde_json::from_slice::<Value>(&share.body.unwrap()).unwrap();
        assert_eq!(body["edits"], json!(["base", "line:a", "other:b"]));
        assert_eq!(body["feed_id"], "f");
        assert!(share.key.contains("[\"line\",3,\"a\"]"));
    }

    #[test]
    fn feeds_and_fares_change_the_request() {
        let share = apply(
            &[
                json!({"kind": "feeds", "add": ["c"], "remove": ["a"]}),
                json!({"kind": "transit", "fares": {"cap": 5.0}}),
            ],
            Analysis::TransitRoute,
            json!({"feed_set": "both", "request": {"fares": {"source": "gtfs"}}}),
        );
        let body = serde_json::from_slice::<Value>(&share.body.unwrap()).unwrap();
        assert_eq!(body["feed_ids"], json!(["b", "c"]));
        assert!(body.get("feed_set").is_none());
        assert_eq!(
            body["request"]["fares"],
            json!({"source": "gtfs", "cap": 5.0})
        );
    }

    #[test]
    fn modes_of_location_allocation_take_the_edits() {
        let share = apply(
            &[json!({"kind": "transit", "feed_id": "f",
                     "operations": [{"op": "remove_routes", "select": {"route_ids": ["r"]}}]})],
            Analysis::LocationAllocation,
            json!({"request": {"modes": [{"type": "street"}, {"type": "transit", "feed_id": "f"}]}}),
        );
        let body = serde_json::from_slice::<Value>(&share.body.unwrap()).unwrap();
        let modes = &body["request"]["modes"];
        assert!(modes[0].get("edits").is_none());
        assert_eq!(
            modes[1]["edits"][0]["edit"]["base"]["feed_ids"],
            json!(["f"])
        );
    }

    #[test]
    fn a_street_analysis_lists_the_change_as_not_applicable() {
        let share = apply(
            &[json!({"kind": "transit", "edits": ["line"]})],
            Analysis::Route,
            json!({"request": {}}),
        );
        assert!(share.body.is_none());
        assert_eq!(share.not_applicable, vec!["s/1".to_string()]);
    }
}
