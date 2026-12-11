//! Where documents live: a small interface, a store on files and a store in
//! memory. The functions on top keep versions, references and authorship.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Serialize;
use serde_json::Value;

use crate::{
    DocumentInfo, EDITS_SCHEMA, PART_SCHEMA, PLAN_SCHEMA, Part, PartEntry, Plan, Result,
    SCENARIO_SCHEMA, Scenario, ScenarioError,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentKind {
    Part,
    Scenario,
    Plan,
    /// Edit logs of the street network ([`crate::edits::log`]).
    Edits,
}

impl DocumentKind {
    pub const ALL: [Self; 4] = [Self::Part, Self::Scenario, Self::Plan, Self::Edits];

    /// Directory and URL name.
    pub fn plural(self) -> &'static str {
        match self {
            Self::Part => "parts",
            Self::Scenario => "scenarios",
            Self::Plan => "plans",
            Self::Edits => "edits",
        }
    }

    pub fn singular(self) -> &'static str {
        match self {
            Self::Part => "part",
            Self::Scenario => "scenario",
            Self::Plan => "plan",
            Self::Edits => "edits",
        }
    }

    pub fn schema(self) -> &'static str {
        match self {
            Self::Part => PART_SCHEMA,
            Self::Scenario => SCENARIO_SCHEMA,
            Self::Plan => PLAN_SCHEMA,
            Self::Edits => EDITS_SCHEMA,
        }
    }

    pub fn of(value: &Value) -> Option<Self> {
        let schema = value.get("schema")?.as_str()?;
        Self::ALL.into_iter().find(|kind| kind.schema() == schema)
    }
}

/// `id` (the latest version) or `id@version`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Reference {
    pub id: String,
    pub version: Option<u32>,
}

impl Reference {
    pub fn parse(raw: &str) -> Result<Self> {
        let (id, version) = match raw.split_once('@') {
            Some((id, version)) => (
                id,
                Some(
                    version
                        .parse::<u32>()
                        .ok()
                        .filter(|v| *v > 0)
                        .ok_or_else(|| {
                            ScenarioError::invalid(format!("'{raw}' is not 'id' or 'id@version'"))
                        })?,
                ),
            ),
            None => (raw, None),
        };
        check_id(id)?;
        Ok(Self {
            id: id.to_string(),
            version,
        })
    }
}

impl std::fmt::Display for Reference {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.version {
            Some(version) => write!(formatter, "{}@{version}", self.id),
            None => formatter.write_str(&self.id),
        }
    }
}

/// Ids are file names, so they take letters, digits, `-`, `_` and `.`.
pub fn check_id(id: &str) -> Result<()> {
    let valid = !id.is_empty()
        && id.len() <= 80
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte));
    if valid {
        Ok(())
    } else {
        Err(ScenarioError::invalid(format!(
            "'{id}' is not an id: use 1 to 80 letters, digits, '-', '_' and '.', not starting with '.'"
        )))
    }
}

/// Saved versions of documents. A version never changes after it is written.
pub trait PlannerStore: Send + Sync {
    fn ids(&self, kind: DocumentKind) -> Result<Vec<String>>;
    /// Ascending; empty for an unknown id.
    fn versions(&self, kind: DocumentKind, id: &str) -> Result<Vec<u32>>;
    fn read(&self, kind: DocumentKind, id: &str, version: u32) -> Result<Option<Value>>;
    /// Writes a new version. Returns false when the version exists.
    fn write(&self, kind: DocumentKind, id: &str, version: u32, document: &Value) -> Result<bool>;
    fn remove(&self, kind: DocumentKind, id: &str) -> Result<()>;

    /// The document that a reference names.
    fn find(&self, kind: DocumentKind, reference: &Reference) -> Result<Value> {
        let missing = || {
            ScenarioError::NotFound(format!(
                "the {} '{reference}' does not exist",
                kind.singular()
            ))
        };
        let version = match reference.version {
            Some(version) => version,
            None => *self
                .versions(kind, &reference.id)?
                .last()
                .ok_or_else(missing)?,
        };
        self.read(kind, &reference.id, version)?.ok_or_else(missing)
    }
}

/// A store with no documents, for requests that hold their documents inline.
pub struct EmptyStore;

impl PlannerStore for EmptyStore {
    fn ids(&self, _: DocumentKind) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    fn versions(&self, _: DocumentKind, _: &str) -> Result<Vec<u32>> {
        Ok(Vec::new())
    }
    fn read(&self, _: DocumentKind, _: &str, _: u32) -> Result<Option<Value>> {
        Ok(None)
    }
    fn write(&self, _: DocumentKind, _: &str, _: u32, _: &Value) -> Result<bool> {
        Err(ScenarioError::invalid("this store takes no documents"))
    }
    fn remove(&self, _: DocumentKind, _: &str) -> Result<()> {
        Ok(())
    }
}

#[derive(Default)]
pub struct MemoryStore {
    documents: Mutex<BTreeMap<(DocumentKind, String, u32), Value>>,
}

impl PlannerStore for MemoryStore {
    fn ids(&self, kind: DocumentKind) -> Result<Vec<String>> {
        let documents = self.documents.lock().expect("planner store poisoned");
        let mut ids = documents
            .keys()
            .filter(|(found, ..)| *found == kind)
            .map(|(_, id, _)| id.clone())
            .collect::<Vec<_>>();
        ids.dedup();
        Ok(ids)
    }

    fn versions(&self, kind: DocumentKind, id: &str) -> Result<Vec<u32>> {
        let documents = self.documents.lock().expect("planner store poisoned");
        Ok(documents
            .keys()
            .filter(|(found, name, _)| *found == kind && name == id)
            .map(|&(.., version)| version)
            .collect())
    }

    fn read(&self, kind: DocumentKind, id: &str, version: u32) -> Result<Option<Value>> {
        let documents = self.documents.lock().expect("planner store poisoned");
        Ok(documents.get(&(kind, id.to_string(), version)).cloned())
    }

    fn write(&self, kind: DocumentKind, id: &str, version: u32, document: &Value) -> Result<bool> {
        let mut documents = self.documents.lock().expect("planner store poisoned");
        let key = (kind, id.to_string(), version);
        if documents.contains_key(&key) {
            return Ok(false);
        }
        documents.insert(key, document.clone());
        Ok(true)
    }

    fn remove(&self, kind: DocumentKind, id: &str) -> Result<()> {
        let mut documents = self.documents.lock().expect("planner store poisoned");
        documents.retain(|(found, name, _), _| *found != kind || name != id);
        Ok(())
    }
}

/// `<root>/<kind>/<id>/<version>.json`.
pub struct FileStore {
    root: PathBuf,
}

impl FileStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn directory(&self, kind: DocumentKind, id: &str) -> Result<PathBuf> {
        check_id(id)?;
        Ok(self.root.join(kind.plural()).join(id))
    }
}

fn entries(directory: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(file_error(directory, error)),
    };
    let mut names = entries
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|error| file_error(directory, error))?;
    names.sort();
    Ok(names)
}

fn file_error(path: &Path, error: impl std::fmt::Display) -> ScenarioError {
    ScenarioError::Internal(format!("{}: {error}", path.display()))
}

impl PlannerStore for FileStore {
    fn ids(&self, kind: DocumentKind) -> Result<Vec<String>> {
        let mut ids = entries(&self.root.join(kind.plural()))?;
        ids.retain(|id| check_id(id).is_ok());
        Ok(ids)
    }

    fn versions(&self, kind: DocumentKind, id: &str) -> Result<Vec<u32>> {
        let mut versions = entries(&self.directory(kind, id)?)?
            .iter()
            .filter_map(|name| name.strip_suffix(".json")?.parse().ok())
            .collect::<Vec<u32>>();
        versions.sort_unstable();
        Ok(versions)
    }

    fn read(&self, kind: DocumentKind, id: &str, version: u32) -> Result<Option<Value>> {
        let path = self.directory(kind, id)?.join(format!("{version}.json"));
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|error| file_error(&path, error)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(file_error(&path, error)),
        }
    }

    fn write(&self, kind: DocumentKind, id: &str, version: u32, document: &Value) -> Result<bool> {
        let directory = self.directory(kind, id)?;
        fs::create_dir_all(&directory).map_err(|error| file_error(&directory, error))?;
        let path = directory.join(format!("{version}.json"));
        let text = serde_json::to_string_pretty(document).map_err(ScenarioError::internal)?;
        // The whole file appears under its name at once, and only when the
        // name is free: two writers of one version cannot both succeed.
        let unique = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let draft = directory.join(format!(".{version}.{}.{unique}.tmp", process_id()));
        fs::write(&draft, text + "\n").map_err(|error| file_error(&draft, error))?;
        let linked = publish(&draft, &path);
        let _ = fs::remove_file(&draft);
        match linked {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(file_error(&path, error)),
        }
    }

    fn remove(&self, kind: DocumentKind, id: &str) -> Result<()> {
        let directory = self.directory(kind, id)?;
        match fs::remove_dir_all(&directory) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(file_error(&directory, error)),
        }
    }
}

static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(not(target_family = "wasm"))]
fn process_id() -> u32 {
    std::process::id()
}

#[cfg(not(target_family = "wasm"))]
fn publish(draft: &Path, path: &Path) -> std::io::Result<()> {
    fs::hard_link(draft, path)
}

// The browser app has one thread and one writer.
#[cfg(target_family = "wasm")]
fn process_id() -> u32 {
    0
}

#[cfg(target_family = "wasm")]
fn publish(draft: &Path, path: &Path) -> std::io::Result<()> {
    if path.exists() {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    fs::copy(draft, path).map(|_| ())
}

/// One line of a document list.
#[derive(Debug, Clone, Serialize)]
pub struct DocumentSummary {
    pub kind: DocumentKind,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub version: u32,
    pub versions: Vec<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dataset_id: Option<String>,
}

pub fn list(store: &dyn PlannerStore, kind: DocumentKind) -> Result<Vec<DocumentSummary>> {
    let mut summaries = Vec::new();
    for id in store.ids(kind)? {
        let versions = store.versions(kind, &id)?;
        let Some(&version) = versions.last() else {
            continue;
        };
        let Some(document) = store.read(kind, &id, version)? else {
            continue;
        };
        let info = serde_json::from_value::<DocumentInfo>(document).unwrap_or_default();
        summaries.push(DocumentSummary {
            kind,
            id,
            label: info.label,
            version,
            versions,
            author: info.author,
            created_at: info.created_at,
            comment: info.comment,
            dataset_id: info.base.map(|base| base.dataset_id),
        });
    }
    Ok(summaries)
}

#[derive(Debug, Clone, Default)]
pub struct SaveOptions {
    /// The version that the author started from; 0 for a new document.
    pub expected_version: Option<u32>,
    pub author: Option<String>,
    pub comment: Option<String>,
    /// RFC 3339 time of the save.
    pub created_at: Option<String>,
}

/// Writes a document as the next version and returns it as stored. The
/// caller has validated it.
pub fn save(
    store: &dyn PlannerStore,
    kind: DocumentKind,
    document: &Value,
    options: &SaveOptions,
) -> Result<Value> {
    let id = document
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| ScenarioError::invalid("a document needs 'id' to be saved"))?
        .to_string();
    check_id(&id)?;
    let latest = store.versions(kind, &id)?.last().copied().unwrap_or(0);
    let stale = || {
        ScenarioError::Conflict(format!(
            "the {} '{id}' has a newer version; read it again and repeat the change",
            kind.singular()
        ))
    };
    if options
        .expected_version
        .is_some_and(|expected| expected != latest)
    {
        return Err(stale());
    }
    let mut stored = document.clone();
    let object = stored
        .as_object_mut()
        .ok_or_else(|| ScenarioError::invalid("a document is a JSON object"))?;
    object.insert("schema".into(), kind.schema().into());
    for (name, value) in [
        ("author", &options.author),
        ("comment", &options.comment),
        ("created_at", &options.created_at),
    ] {
        match value {
            Some(value) => object.insert(name.into(), value.clone().into()),
            // The old comment says why the old version was made.
            None if name == "comment" => object.remove(name),
            None => None,
        };
    }
    for version in latest + 1.. {
        stored["version"] = version.into();
        if store.write(kind, &id, version, &stored)? {
            return Ok(stored);
        }
        if options.expected_version.is_some() {
            return Err(stale());
        }
    }
    unreachable!("a version is free")
}

/// Removes every version. Fails when another document refers to the
/// document, unless `force` is set.
pub fn delete(store: &dyn PlannerStore, kind: DocumentKind, id: &str, force: bool) -> Result<()> {
    if store.versions(kind, id)?.is_empty() {
        return Err(ScenarioError::NotFound(format!(
            "the {} '{id}' does not exist",
            kind.singular()
        )));
    }
    if !force {
        let users = referrers(store, kind, id)?;
        if !users.is_empty() {
            return Err(ScenarioError::Conflict(format!(
                "the {} '{id}' is used by {}; delete with force to remove it anyway",
                kind.singular(),
                users.join(", ")
            )));
        }
    }
    store.remove(kind, id)
}

/// The documents whose latest version refers to a document.
pub fn referrers(store: &dyn PlannerStore, kind: DocumentKind, id: &str) -> Result<Vec<String>> {
    let mut users = Vec::new();
    for user_kind in DocumentKind::ALL {
        for user in store.ids(user_kind)? {
            let document = store.find(
                user_kind,
                &Reference {
                    id: user.clone(),
                    version: None,
                },
            )?;
            if references(user_kind, &document)?
                .iter()
                .any(|(found, reference)| *found == kind && reference.id == id)
            {
                users.push(format!("{} '{user}'", user_kind.singular()));
            }
        }
    }
    Ok(users)
}

/// The references that a document holds itself, also in inline documents.
pub fn references(kind: DocumentKind, document: &Value) -> Result<Vec<(DocumentKind, Reference)>> {
    let mut found = Vec::new();
    visit_references(kind, document, &mut |kind, raw| {
        found.push((kind, Reference::parse(raw)?));
        Ok(None)
    })?;
    Ok(found)
}

/// Calls `visit` for each reference; a returned text takes its place in the
/// returned document.
pub fn visit_references(
    kind: DocumentKind,
    document: &Value,
    visit: &mut dyn FnMut(DocumentKind, &str) -> Result<Option<String>>,
) -> Result<Value> {
    let replace = |raw: &mut String,
                   kind: DocumentKind,
                   visit: &mut dyn FnMut(DocumentKind, &str) -> Result<Option<String>>|
     -> Result<()> {
        if let Some(new) = visit(kind, raw)? {
            *raw = new;
        }
        Ok(())
    };
    match kind {
        DocumentKind::Part => {
            let mut part = document.clone();
            let variants = part.get_mut("variants").and_then(Value::as_object_mut);
            for variant in variants.into_iter().flat_map(|all| all.values_mut()) {
                visit_changes(variant, visit)?;
            }
            visit_changes(&mut part, visit)?;
            Ok(part)
        }
        // A file holds a log as one entry without references.
        DocumentKind::Edits => Ok(document.clone()),
        DocumentKind::Scenario => {
            let mut scenario = Scenario::from_value(document)?;
            if let Some(base) = &mut scenario.based_on {
                replace(base, DocumentKind::Scenario, visit)?;
            }
            for entry in &mut scenario.parts {
                match entry {
                    PartEntry::Reference(raw) => replace(raw, DocumentKind::Part, visit)?,
                    PartEntry::Use(part) => {
                        if let Value::String(raw) = &mut part.part {
                            replace(raw, DocumentKind::Part, visit)?;
                        } else {
                            part.part = visit_references(DocumentKind::Part, &part.part, visit)?;
                        }
                    }
                }
            }
            let mut scenario = scenario.to_value();
            visit_changes(&mut scenario, visit)?;
            Ok(scenario)
        }
        DocumentKind::Plan => {
            let mut plan = Plan::from_value(document)?;
            let Plan {
                baseline,
                scenarios,
                sweeps,
                phases,
                ..
            } = &mut plan;
            let values = baseline
                .iter_mut()
                .chain(scenarios)
                .chain(sweeps.iter_mut().map(|sweep| &mut sweep.scenario))
                .chain(phases.iter_mut().map(|phase| &mut phase.scenario));
            for value in values {
                visit_scenario_value(value, visit)?;
            }
            Ok(plan.to_value())
        }
    }
}

/// Visits the edit logs that the `changes` of a document refer to.
fn visit_changes(
    document: &mut Value,
    visit: &mut dyn FnMut(DocumentKind, &str) -> Result<Option<String>>,
) -> Result<()> {
    let changes = document.get_mut("changes").and_then(Value::as_array_mut);
    for change in changes.into_iter().flatten() {
        if change.get("kind").and_then(Value::as_str) == Some("network_edit")
            && let Some(Value::String(raw)) = change.get_mut("edits")
            && !raw.contains("${")
            && let Some(new) = visit(DocumentKind::Edits, raw)?
        {
            *raw = new;
        }
    }
    Ok(())
}

/// A scenario in a plan is a reference, a use of one, or a document.
fn visit_scenario_value(
    value: &mut Value,
    visit: &mut dyn FnMut(DocumentKind, &str) -> Result<Option<String>>,
) -> Result<()> {
    match value {
        Value::String(raw) => {
            if let Some(new) = visit(DocumentKind::Scenario, raw)? {
                *raw = new;
            }
            Ok(())
        }
        Value::Object(object) if object.contains_key("scenario") => {
            visit_scenario_value(&mut object["scenario"], visit)
        }
        Value::Object(_) => {
            *value = visit_references(DocumentKind::Scenario, value, visit)?;
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Checks the form of a document: members, changes with default parameter
/// values, and ids. It does not look at references or the dataset.
pub fn validate(kind: DocumentKind, document: &Value) -> Result<()> {
    match kind {
        DocumentKind::Part => crate::resolve::validate_part(&Part::from_value(document)?),
        DocumentKind::Scenario => {
            crate::resolve::validate_scenario(&Scenario::from_value(document)?)
        }
        DocumentKind::Plan => crate::resolve::validate_plan(&Plan::from_value(document)?),
        DocumentKind::Edits => crate::edits::log::EditEntry::from_value(document)?.validate(),
    }
}
