//! Export and import of a document with everything it refers to, as one file.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::store::{
    DocumentKind, PlannerStore, Reference, SaveOptions, references, save, validate,
    visit_references,
};
use crate::{Result, ScenarioError};

pub const BUNDLE_SCHEMA: &str = "netweevil.planner-bundle/1";

#[derive(Debug, Clone, PartialEq)]
pub struct StoredDocument {
    pub kind: DocumentKind,
    pub value: Value,
}

impl StoredDocument {
    pub(crate) fn id(&self) -> &str {
        self.value.get("id").and_then(Value::as_str).unwrap_or("")
    }

    pub(crate) fn version(&self) -> u32 {
        self.value
            .get("version")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannerBundle {
    pub schema: String,
    /// The documents, each after the ones it refers to. The last one is the
    /// document that was exported.
    pub documents: Vec<Value>,
}

/// The document and every document it refers to, each after its references.
pub fn closure(
    store: &dyn PlannerStore,
    kind: DocumentKind,
    value: Value,
) -> Result<Vec<StoredDocument>> {
    let mut documents = Vec::new();
    let mut seen = BTreeSet::new();
    collect(store, kind, value, &mut seen, &mut documents)?;
    Ok(documents)
}

fn collect(
    store: &dyn PlannerStore,
    kind: DocumentKind,
    value: Value,
    seen: &mut BTreeSet<(DocumentKind, String, u32)>,
    documents: &mut Vec<StoredDocument>,
) -> Result<()> {
    let value = match kind {
        DocumentKind::Edits => crate::edits::log::flat(store, &value)?,
        _ => value,
    };
    let document = StoredDocument { kind, value };
    let key = (kind, document.id().to_string(), document.version());
    // A cycle is an error when the scenario is used, not here.
    if !seen.insert(key) && document.version() > 0 {
        return Ok(());
    }
    for (kind, reference) in references(kind, &document.value)? {
        let value = store.find(kind, &reference)?;
        collect(store, kind, value, seen, documents)?;
    }
    documents.push(document);
    Ok(())
}

pub fn export(
    store: &dyn PlannerStore,
    kind: DocumentKind,
    reference: &Reference,
) -> Result<PlannerBundle> {
    let root = store.find(kind, reference)?;
    let mut documents = closure(store, kind, root)?;
    // With two versions of one document in the file, "the latest" is not
    // clear any more: such references name their version.
    let mut versions = BTreeMap::<(DocumentKind, String), BTreeSet<u32>>::new();
    for document in &documents {
        versions
            .entry((document.kind, document.id().to_string()))
            .or_default()
            .insert(document.version());
    }
    for document in &mut documents {
        document.value = visit_references(document.kind, &document.value, &mut |kind, raw| {
            let mut reference = Reference::parse(raw)?;
            let known = versions.get(&(kind, reference.id.clone()));
            if reference.version.is_none()
                && let Some(known) = known.filter(|known| known.len() > 1)
            {
                reference.version = known.last().copied();
                return Ok(Some(reference.to_string()));
            }
            Ok(None)
        })?;
    }
    Ok(PlannerBundle {
        schema: BUNDLE_SCHEMA.into(),
        documents: documents
            .into_iter()
            .map(|document| document.value)
            .collect(),
    })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportedDocument {
    pub kind: DocumentKind,
    pub id: String,
    /// The version in this store.
    pub version: u32,
    /// `added`, or `kept` when the same content was there.
    pub state: &'static str,
}

/// Writes the documents of a bundle. Versions are those of this store, and
/// references with a version follow.
pub fn import(
    store: &dyn PlannerStore,
    bundle: &PlannerBundle,
    created_at: Option<String>,
) -> Result<Vec<ImportedDocument>> {
    if bundle.schema != BUNDLE_SCHEMA {
        return Err(ScenarioError::invalid(format!(
            "the file has schema '{}', expected '{BUNDLE_SCHEMA}'",
            bundle.schema
        )));
    }
    let documents = bundle
        .documents
        .iter()
        .map(|value| {
            let kind = DocumentKind::of(value)
                .ok_or_else(|| ScenarioError::invalid("a document has no known 'schema'"))?;
            validate(kind, value)?;
            Ok(StoredDocument {
                kind,
                value: value.clone(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut new_versions = BTreeMap::<(DocumentKind, String, u32), u32>::new();
    let mut imported = Vec::new();
    for document in documents {
        let (kind, id) = (document.kind, document.id().to_string());
        let value = visit_references(kind, &document.value, &mut |kind, raw| {
            let mut reference = Reference::parse(raw)?;
            let Some(version) = reference.version else {
                return Ok(None);
            };
            let new = new_versions
                .get(&(kind, reference.id.clone(), version))
                .ok_or_else(|| {
                    ScenarioError::invalid(format!(
                        "the file does not hold the {} '{reference}' before its use",
                        kind.singular()
                    ))
                })?;
            reference.version = Some(*new);
            Ok(Some(reference.to_string()))
        })?;
        let latest = match store.versions(kind, &id)?.last() {
            Some(&version) => store
                .read(kind, &id, version)?
                .map(|value| (version, value)),
            None => None,
        };
        // The rewrite of references also writes members with default values.
        let latest = match latest {
            Some((version, known)) => {
                let known = visit_references(kind, &known, &mut |_, _| Ok(None))?;
                (content(&known) == content(&value)).then_some(version)
            }
            None => None,
        };
        let (version, state) = match latest {
            Some(version) => (version, "kept"),
            _ => {
                let options = SaveOptions {
                    comment: value
                        .get("comment")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    created_at: match value.get("created_at") {
                        Some(_) => None,
                        None => created_at.clone(),
                    },
                    ..Default::default()
                };
                let saved = save(store, kind, &value, &options)?;
                let version = saved["version"].as_u64().unwrap_or(1) as u32;
                (version, "added")
            }
        };
        new_versions.insert((kind, id.clone(), document.version()), version);
        imported.push(ImportedDocument {
            kind,
            id,
            version,
            state,
        });
    }
    Ok(imported)
}

/// A document without the members that only say who saved it and when.
fn content(value: &Value) -> Value {
    let mut value = value.clone();
    if let Some(object) = value.as_object_mut() {
        for name in ["version", "author", "created_at", "comment"] {
            object.remove(name);
        }
    }
    value
}
