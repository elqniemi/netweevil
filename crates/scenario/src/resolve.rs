//! From documents to a flat, ordered list of changes: follows references,
//! gives parameters their values and expands plans.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::{Value, json};

use crate::params::{parameter_values, substitute, used_parameters};
use crate::store::{DocumentKind, PlannerStore, Reference, check_id};
use crate::{
    Change, ChangeKind, ConflictPolicy, DocumentInfo, MAX_PLAN_SCENARIOS, ParameterValues, Part,
    PartEntry, PartUse, Plan, PlannedAnalysis, Result, Scenario, ScenarioError, ScenarioUse,
};

/// A change and where it comes from, for reports.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedChange {
    /// `part@version/change` or `scenario/change`.
    pub origin: String,
    pub change: Change,
}

/// A scenario with its changes in the order in which they apply.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedScenario {
    pub id: String,
    pub label: Option<String>,
    /// `None` for a document that was not stored.
    pub version: Option<u32>,
    pub changes: Vec<ResolvedChange>,
    pub at: Option<String>,
    pub holidays: Vec<String>,
    /// The stored documents behind the changes.
    pub sources: Vec<Source>,
    /// The documents with a `base`: the build of the dataset that their ids
    /// belong to.
    pub made_on: Vec<MadeOn>,
    /// Said about the documents, for the response.
    pub warnings: Vec<String>,
}

/// A document of a scenario that was made on a build of a dataset.
#[derive(Debug, Clone, PartialEq)]
pub struct MadeOn {
    /// `part 'p@2'`, `scenario 's'`, `plan 'p'` or `edits 'e@3'`.
    pub document: String,
    /// Id of the topology bundle.
    pub topology: String,
    /// It names edges or nodes by id.
    pub names_ids: bool,
}

impl MadeOn {
    fn of(kind: &str, info: &DocumentInfo) -> Option<Self> {
        let base = info.base.as_ref()?;
        let document = match (info.id.as_str(), info.version) {
            ("", _) => kind.to_string(),
            (id, 0) => format!("{kind} '{id}'"),
            (id, version) => format!("{kind} '{id}@{version}'"),
        };
        Some(Self {
            document,
            topology: base.topology.clone(),
            names_ids: !base.anchors.is_empty() || !base.nodes.is_empty(),
        })
    }
}

/// A stored document that a scenario uses.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Source {
    pub kind: DocumentKind,
    pub id: String,
    pub version: u32,
    /// Topology bundle of the dataset that it was made on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topology: Option<String>,
}

fn source(kind: DocumentKind, info: &DocumentInfo) -> Option<Source> {
    (info.version > 0).then(|| Source {
        kind,
        id: info.id.clone(),
        version: info.version,
        topology: info.base.as_ref().map(|base| base.topology.clone()),
    })
}

impl ResolvedScenario {
    fn add_source(&mut self, source: Option<Source>) {
        let new = source.filter(|source| !self.sources.contains(source));
        self.sources.extend(new);
    }

    /// A scenario document that needs no other one.
    pub fn to_document(&self) -> Value {
        let changes = self.changes.iter().map(|resolved| {
            let change = Change {
                id: Some(resolved.origin.clone()),
                ..resolved.change.clone()
            };
            change.to_value()
        });
        let mut document = json!({
            "schema": DocumentKind::Scenario.schema(),
            "id": self.id,
            "changes": changes.collect::<Vec<_>>(),
        });
        if let Some(label) = &self.label {
            document["label"] = label.as_str().into();
        }
        if let Some(at) = &self.at {
            document["at"] = at.as_str().into();
        }
        if !self.holidays.is_empty() {
            document["holidays"] = json!(self.holidays);
        }
        document
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedPlan {
    pub id: String,
    pub label: Option<String>,
    pub version: Option<u32>,
    pub baseline: ResolvedScenario,
    pub scenarios: Vec<ResolvedScenario>,
    pub conflicts: ConflictPolicy,
    pub analyses: Vec<PlannedAnalysis>,
}

impl ResolvedPlan {
    /// A plan document that needs no other one: the same scenarios also
    /// after the stored ones got new versions.
    pub fn to_document(&self) -> Value {
        let scenarios = self.scenarios.iter().map(ResolvedScenario::to_document);
        let mut document = json!({
            "schema": DocumentKind::Plan.schema(),
            "id": self.id,
            "baseline": self.baseline.to_document(),
            "scenarios": scenarios.collect::<Vec<_>>(),
            "conflicts": self.conflicts,
        });
        if let Some(label) = &self.label {
            document["label"] = label.as_str().into();
        }
        document
    }
}

/// Resolves the value of a `scenario` member: a reference, an object with
/// `scenario`, a scenario document, or an overlay with `features`.
pub fn resolve_scenario(store: &dyn PlannerStore, value: &Value) -> Result<ResolvedScenario> {
    resolve_use(store, as_use(value)?)
}

fn as_use(value: &Value) -> Result<ScenarioUse> {
    match value {
        Value::Object(object) if object.contains_key("scenario") => {
            serde_json::from_value(value.clone())
                .map_err(|error| ScenarioError::invalid(format!("'scenario': {error}")))
        }
        Value::String(_) | Value::Object(_) => Ok(ScenarioUse {
            scenario: value.clone(),
            ..Default::default()
        }),
        _ => Err(ScenarioError::invalid(
            "'scenario' is a reference or a scenario document",
        )),
    }
}

fn resolve_use(store: &dyn PlannerStore, given: ScenarioUse) -> Result<ResolvedScenario> {
    let scenario = load_scenario(store, &given.scenario)?;
    let mut resolver = Resolver {
        store,
        used: BTreeSet::new(),
        chain: Vec::new(),
        made_on: Vec::new(),
    };
    let mut resolved = resolver.scenario(&scenario, &given.parameters)?;
    for made_on in std::mem::take(&mut resolver.made_on) {
        if !resolved.made_on.contains(&made_on) {
            resolved.made_on.push(made_on);
        }
    }
    if let Some(unused) = given
        .parameters
        .keys()
        .find(|name| !resolver.used.contains(*name))
    {
        return Err(ScenarioError::invalid(format!(
            "no change of scenario '{}' uses the parameter '{unused}'",
            resolved.id
        )));
    }
    if given.at.is_some() {
        resolved.at = given.at;
    }
    if let Some(id) = given.id {
        check_id(&id)?;
        resolved.id = id;
    }
    if given.label.is_some() {
        resolved.label = given.label;
    }
    Ok(resolved)
}

fn load_scenario(store: &dyn PlannerStore, value: &Value) -> Result<Scenario> {
    match value {
        Value::String(raw) => {
            let reference = Reference::parse(raw)?;
            Scenario::from_value(&store.find(DocumentKind::Scenario, &reference)?)
        }
        Value::Object(object) if object.contains_key("features") => {
            crate::convert::overlay_scenario(value)
        }
        _ => Scenario::from_value(value),
    }
}

struct Resolver<'a> {
    store: &'a dyn PlannerStore,
    /// Names of parameters that some change took.
    used: BTreeSet<String>,
    /// The scenarios being resolved, to find cycles.
    chain: Vec<String>,
    made_on: Vec<MadeOn>,
}

impl Resolver<'_> {
    /// `given` holds the values of the user of this scenario; they win over
    /// the values that the scenario states.
    fn scenario(
        &mut self,
        scenario: &Scenario,
        given: &ParameterValues,
    ) -> Result<ResolvedScenario> {
        let id = scenario.info.id.clone();
        if !id.is_empty() {
            check_id(&id)?;
            if self.chain.contains(&id) {
                return Err(ScenarioError::invalid(format!(
                    "scenario '{id}' is based on itself through {}",
                    self.chain.join(", ")
                )));
            }
        }
        self.chain.push(id.clone());
        let mut values = scenario.parameters.clone();
        values.extend(given.clone());

        let mut resolved = match &scenario.based_on {
            Some(raw) => {
                let base = load_scenario(self.store, &Value::String(raw.clone()))?;
                self.scenario(&base, &values)?
            }
            None => ResolvedScenario::default(),
        };
        for entry in &scenario.parts {
            let entry = match entry {
                PartEntry::Reference(raw) => PartUse {
                    part: raw.clone().into(),
                    enabled: true,
                    ..Default::default()
                },
                PartEntry::Use(entry) => entry.clone(),
            };
            if entry.enabled {
                self.part(&entry, &values, &mut resolved)?;
            }
        }
        let name = if id.is_empty() { "scenario" } else { &id };
        self.changes(&scenario.changes, &values, name, &mut resolved.changes)?;

        self.chain.pop();
        resolved.id = if id.is_empty() { "scenario".into() } else { id };
        resolved.label = scenario.info.label.clone();
        resolved.add_source(source(DocumentKind::Scenario, &scenario.info));
        self.made_on.extend(MadeOn::of("scenario", &scenario.info));
        resolved.version = (scenario.info.version > 0).then_some(scenario.info.version);
        if scenario.at.is_some() {
            resolved.at = scenario.at.clone();
        }
        for holiday in &scenario.holidays {
            if !resolved.holidays.contains(holiday) {
                resolved.holidays.push(holiday.clone());
            }
        }
        Ok(resolved)
    }

    fn part(
        &mut self,
        entry: &PartUse,
        outer: &ParameterValues,
        resolved: &mut ResolvedScenario,
    ) -> Result<()> {
        let part = match &entry.part {
            Value::String(raw) => Part::from_value(
                &self
                    .store
                    .find(DocumentKind::Part, &Reference::parse(raw)?)?,
            )?,
            document => Part::from_value(document)?,
        };
        let name = match (part.info.id.as_str(), part.info.version) {
            ("", _) => "part".to_string(),
            (id, 0) => id.to_string(),
            (id, version) => format!("{id}@{version}"),
        };
        let within = |error: ScenarioError| error.within(format!("part '{name}'"));
        let variant = match &entry.variant {
            Some(wanted) => Some(part.variants.get(wanted).ok_or_else(|| {
                within(ScenarioError::invalid(format!(
                    "it has no variant '{wanted}'"
                )))
            })?),
            None => None,
        };
        if let Some(unknown) = entry
            .parameters
            .keys()
            .find(|name| !part.parameters.contains_key(*name))
        {
            return Err(within(ScenarioError::invalid(format!(
                "it has no parameter '{unknown}'"
            ))));
        }
        // A value of an entry can itself take a parameter of the scenario.
        let mut own = ParameterValues::new();
        for (key, value) in &entry.parameters {
            used_parameters(value, &mut self.used);
            own.insert(key.clone(), substitute(value, outer).map_err(within)?);
        }
        let none = ParameterValues::new();
        let variant_values = variant.map_or(&none, |variant| &variant.parameters);
        let values =
            parameter_values(&part.parameters, [variant_values, &own, outer]).map_err(within)?;
        let list = variant
            .and_then(|variant| variant.changes.as_ref())
            .unwrap_or(&part.changes);
        resolved.add_source(source(DocumentKind::Part, &part.info));
        self.made_on.extend(MadeOn::of("part", &part.info));
        self.changes(list, &values, &name, &mut resolved.changes)
    }

    fn changes(
        &mut self,
        list: &[Value],
        values: &ParameterValues,
        name: &str,
        changes: &mut Vec<ResolvedChange>,
    ) -> Result<()> {
        for (index, raw) in list.iter().enumerate() {
            used_parameters(raw, &mut self.used);
            let label = match raw.get("id") {
                Some(Value::String(id)) => id.clone(),
                Some(Value::Number(id)) => id.to_string(),
                _ => (index + 1).to_string(),
            };
            let origin = format!("{name}/{label}");
            let change = substitute(raw, values)
                .and_then(|value| Change::from_value(&value))
                .and_then(|mut change| {
                    if let ChangeKind::NetworkEdit(edit) = &mut change.kind
                        && let Some(log) = crate::edits::log::expand(self.store, edit)?
                    {
                        self.made_on.push(log);
                    }
                    Ok(change)
                })
                .map_err(|error| error.within(format!("change '{origin}'")))?;
            changes.push(ResolvedChange { origin, change });
        }
        Ok(())
    }
}

/// Resolves the value of a `plan` member: a reference or a plan document.
pub fn resolve_plan(store: &dyn PlannerStore, value: &Value) -> Result<ResolvedPlan> {
    let plan = match value {
        Value::String(raw) => {
            Plan::from_value(&store.find(DocumentKind::Plan, &Reference::parse(raw)?)?)?
        }
        Value::Object(_) => Plan::from_value(value)?,
        _ => {
            return Err(ScenarioError::invalid(
                "'plan' is a reference or a plan document",
            ));
        }
    };
    // The scenarios written into the plan have the base of the plan.
    let made_on = MadeOn::of("plan", &plan.info);
    let mut baseline = match plan.baseline.as_ref().filter(|value| !value.is_null()) {
        Some(value) => resolve_scenario(store, value)?,
        None => ResolvedScenario {
            id: "baseline".into(),
            ..Default::default()
        },
    };
    let mut scenarios = Vec::new();
    for given in scenario_uses(&plan)? {
        let name = given.id.clone();
        scenarios.push(resolve_use(store, given).map_err(|error| match name {
            Some(name) => error.within(format!("scenario '{name}' of the plan")),
            None => error,
        })?);
    }
    let mut ids = BTreeSet::from([baseline.id.clone()]);
    if let Some(twice) = scenarios
        .iter()
        .find(|scenario| !ids.insert(scenario.id.clone()))
    {
        return Err(ScenarioError::invalid(format!(
            "two scenarios of the plan have the id '{}'; give one of them another 'id'",
            twice.id
        )));
    }
    for scenario in std::iter::once(&mut baseline).chain(&mut scenarios) {
        scenario.made_on.extend(made_on.clone());
    }
    Ok(ResolvedPlan {
        id: if plan.info.id.is_empty() {
            "plan".into()
        } else {
            plan.info.id
        },
        label: plan.info.label,
        version: (plan.info.version > 0).then_some(plan.info.version),
        baseline,
        scenarios,
        conflicts: plan.conflicts,
        analyses: plan.analyses,
    })
}

/// The scenarios of a plan with their sweeps and phases written out.
fn scenario_uses(plan: &Plan) -> Result<Vec<ScenarioUse>> {
    let mut uses = plan
        .scenarios
        .iter()
        .map(as_use)
        .collect::<Result<Vec<_>>>()?;
    for sweep in &plan.sweeps {
        let count = sweep
            .parameters
            .values()
            .try_fold(1_usize, |count, values| count.checked_mul(values.len()))
            .unwrap_or(usize::MAX);
        if sweep.parameters.is_empty() || count == 0 {
            return Err(ScenarioError::invalid(format!(
                "sweep '{}' needs parameters with values",
                sweep.id
            )));
        }
        if count > MAX_PLAN_SCENARIOS {
            return Err(too_many());
        }
        let mut combinations = vec![ParameterValues::new()];
        for (name, values) in &sweep.parameters {
            combinations = combinations
                .iter()
                .flat_map(|known| {
                    values.iter().map(move |value| {
                        let mut combination = known.clone();
                        combination.insert(name.clone(), value.clone());
                        combination
                    })
                })
                .collect();
        }
        for parameters in combinations {
            let suffix = parameters
                .values()
                .map(id_text)
                .collect::<Vec<_>>()
                .join("-");
            let label = parameters
                .iter()
                .map(|(name, value)| format!("{name} = {}", plain(value)))
                .collect::<Vec<_>>()
                .join(", ");
            uses.push(ScenarioUse {
                scenario: sweep.scenario.clone(),
                id: Some(format!("{}-{suffix}", sweep.id)),
                label: Some(label),
                parameters,
                at: sweep.at.clone(),
            });
        }
    }
    for phase in &plan.phases {
        let at = match &phase.at {
            Some(time) if !time.contains('T') && time.contains(':') => {
                format!("{}T{time}", phase.date)
            }
            Some(at) => at.clone(),
            None => phase.date.clone(),
        };
        uses.push(ScenarioUse {
            scenario: phase.scenario.clone(),
            id: Some(phase.id.clone()),
            label: phase.label.clone(),
            parameters: phase.parameters.clone(),
            at: Some(at),
        });
    }
    if uses.len() > MAX_PLAN_SCENARIOS {
        return Err(too_many());
    }
    Ok(uses)
}

fn too_many() -> ScenarioError {
    ScenarioError::invalid(format!(
        "a plan expands to at most {MAX_PLAN_SCENARIOS} scenarios"
    ))
}

fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn id_text(value: &Value) -> String {
    plain(value)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(24)
        .collect()
}

pub(crate) fn validate_part(part: &Part) -> Result<()> {
    let mut lists = vec![(ParameterValues::new(), &part.changes)];
    for (name, variant) in &part.variants {
        if let Some(unknown) = variant
            .parameters
            .keys()
            .find(|key| !part.parameters.contains_key(*key))
        {
            return Err(ScenarioError::invalid(format!(
                "variant '{name}' gives the parameter '{unknown}', which the part does not declare"
            )));
        }
        lists.push((
            variant.parameters.clone(),
            variant.changes.as_ref().unwrap_or(&part.changes),
        ));
    }
    for (given, changes) in lists {
        let values = parameter_values(&part.parameters, [&given])?;
        check_changes(changes, &values, Some(&part.parameters))?;
    }
    Ok(())
}

/// Changes whose parameters have no default are only checked for names.
fn check_changes(
    changes: &[Value],
    values: &ParameterValues,
    declared: Option<&BTreeMap<String, crate::Parameter>>,
) -> Result<()> {
    for (index, change) in changes.iter().enumerate() {
        let within =
            |error: ScenarioError| error.within(format!("change {} of the list", index + 1));
        let mut names = BTreeSet::new();
        used_parameters(change, &mut names);
        if let Some(declared) = declared
            && let Some(unknown) = names.iter().find(|name| !declared.contains_key(*name))
        {
            return Err(within(ScenarioError::invalid(format!(
                "the part declares no parameter '{unknown}'"
            ))));
        }
        if names.iter().all(|name| values.contains_key(name)) {
            let value = substitute(change, values).map_err(within)?;
            Change::from_value(&value).map_err(within)?;
        }
    }
    Ok(())
}

pub(crate) fn validate_scenario(scenario: &Scenario) -> Result<()> {
    if let Some(base) = &scenario.based_on {
        Reference::parse(base)?;
    }
    for entry in &scenario.parts {
        match entry {
            PartEntry::Reference(raw) => drop(Reference::parse(raw)?),
            PartEntry::Use(entry) => match &entry.part {
                Value::String(raw) => drop(Reference::parse(raw)?),
                document => validate_part(&Part::from_value(document)?)?,
            },
        }
    }
    check_changes(&scenario.changes, &scenario.parameters, None)
}

pub(crate) fn validate_plan(plan: &Plan) -> Result<()> {
    let uses = scenario_uses(plan)?;
    let baseline = plan.baseline.as_ref().filter(|value| !value.is_null());
    let baseline = baseline.map(as_use).transpose()?;
    for given in uses.iter().chain(&baseline) {
        match &given.scenario {
            Value::String(raw) => drop(Reference::parse(raw)?),
            Value::Object(object) if object.contains_key("features") => {
                crate::convert::overlay_scenario(&given.scenario)?;
            }
            document => validate_scenario(&Scenario::from_value(document)?)?,
        }
    }
    let mut ids = BTreeSet::new();
    for analysis in &plan.analyses {
        check_id(&analysis.id)?;
        if !ids.insert(&analysis.id) {
            return Err(ScenarioError::invalid(format!(
                "two analyses of the plan have the id '{}'",
                analysis.id
            )));
        }
    }
    Ok(())
}
