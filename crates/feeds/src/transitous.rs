//! Reads the region files of the Transitous feed list (CC0-1.0).
//!
//! Written from the format description in the documentation of the list and
//! from the files. Every entry is read on its own: a field with a wrong type
//! or an unknown field is reported and the rest of the entry stays.

use serde_json::{Map, Value};

use crate::model::{Attribution, CatalogDiagnostic, FeedLicense};

pub(crate) const ENCRYPTED_PREFIX: &str = "AGE-ENCRYPTED:";

/// One entry of `sources`, before it is resolved.
#[derive(Debug, Clone, Default)]
pub(crate) struct RawSource {
    pub(crate) name: String,
    pub(crate) source_type: String,
    pub(crate) spec: Option<String>,
    pub(crate) url: Option<String>,
    pub(crate) url_override: Option<String>,
    pub(crate) mdb_id: Option<String>,
    pub(crate) atlas_id: Option<String>,
    /// Of `headers` and `http-options.headers`, by name.
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) has_api_key: bool,
    pub(crate) skip: bool,
    pub(crate) skip_reason: Option<String>,
    pub(crate) license: FeedLicense,
    pub(crate) method: Option<String>,
    pub(crate) ignore_tls_errors: bool,
    pub(crate) min_interval_days: Option<u32>,
    pub(crate) function: Option<String>,
    pub(crate) script: Option<String>,
    pub(crate) drop_agency_names: Vec<String>,
    pub(crate) keep_agency_names: Vec<String>,
    pub(crate) drop_shapes: bool,
    pub(crate) extend_calendar: bool,
    pub(crate) fix: bool,
    pub(crate) fix_csv_quotes: bool,
    pub(crate) drop_too_fast_trips: bool,
    pub(crate) display_name_options: bool,
    pub(crate) default_timezone: Option<String>,
}

pub(crate) fn is_encrypted(value: &str) -> bool {
    value.contains(ENCRYPTED_PREFIX)
}

/// Fields that say something about the maintenance of the list, or about a
/// tool that NetWeevil does not use. They change nothing here.
const IGNORED_FIELDS: &[&str] = &[
    "managed-by-script",
    "use-gtfsclean",
    "keep-additional-fields",
    "use-feed-proxy",
    "derive-trip-updates",
    "enable-crowd-sourced-realtime",
    "source-code",
    "url-contact",
];

pub(crate) fn parse_region_file(
    region: &str,
    text: &str,
    diagnostics: &mut Vec<CatalogDiagnostic>,
) -> Vec<RawSource> {
    let file = format!("{region}.json");
    let mut report = |at: String, message: String| {
        diagnostics.push(CatalogDiagnostic { at, message });
    };
    let document: Value = match serde_json::from_str(text) {
        Ok(document) => document,
        Err(error) => {
            report(file, format!("not valid JSON: {error}"));
            return Vec::new();
        }
    };
    let Some(sources) = document.get("sources").and_then(Value::as_array) else {
        report(file, "has no `sources` list".to_string());
        return Vec::new();
    };
    let mut parsed = Vec::with_capacity(sources.len());
    for (index, source) in sources.iter().enumerate() {
        let Some(fields) = source.as_object() else {
            report(format!("{file}#{index}"), "is not an object".to_string());
            continue;
        };
        let Some(name) = fields
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        else {
            report(format!("{file}#{index}"), "has no name".to_string());
            continue;
        };
        let at = format!("{region}/{name}");
        let mut reader = Fields {
            fields,
            problems: Vec::new(),
        };
        let raw = reader.read(name);
        for problem in reader.problems {
            report(at.clone(), problem);
        }
        parsed.push(raw);
    }
    parsed
}

struct Fields<'a> {
    fields: &'a Map<String, Value>,
    problems: Vec<String>,
}

impl Fields<'_> {
    fn read(&mut self, name: &str) -> RawSource {
        let mut raw = RawSource {
            name: name.to_string(),
            ..RawSource::default()
        };
        for (field, value) in self.fields {
            match field.as_str() {
                "name" => {}
                "type" => raw.source_type = self.text(field, value).unwrap_or_default(),
                "spec" => raw.spec = self.text(field, value),
                "url" => raw.url = self.text(field, value),
                "url-override" => raw.url_override = self.text(field, value),
                "mdb-id" => raw.mdb_id = self.id(field, value),
                "transitland-atlas-id" => raw.atlas_id = self.text(field, value),
                "api-key" => raw.has_api_key = !value.is_null(),
                "headers" => self.headers(value, &mut raw),
                "http-options" => self.http_options(value, &mut raw),
                "skip" => raw.skip = self.flag(field, value),
                "skip-reason" => raw.skip_reason = self.text(field, value),
                "license" => raw.license = self.license(value),
                "fetch-interval-days" => raw.min_interval_days = self.number(field, value),
                "function" => raw.function = self.text(field, value),
                "script" => raw.script = self.text(field, value),
                "drop-agency-names" => raw.drop_agency_names = self.names(field, value),
                "keep-agency-names" => raw.keep_agency_names = self.names(field, value),
                "drop-shapes" => raw.drop_shapes = self.flag(field, value),
                "extend-calendar" => raw.extend_calendar = self.flag(field, value),
                "fix" => raw.fix = self.flag(field, value),
                "fix-csv-quotes" => raw.fix_csv_quotes = self.flag(field, value),
                "drop-too-fast-trips" => raw.drop_too_fast_trips = self.flag(field, value),
                "display-name-options" => raw.display_name_options = true,
                "default-timezone" => raw.default_timezone = self.text(field, value),
                known if known.starts_with("x-") || IGNORED_FIELDS.contains(&known) => {}
                unknown => self.problems.push(format!("unknown field `{unknown}`")),
            }
        }
        // JSON objects have no order that counts.
        raw.headers.sort();
        raw.headers.dedup_by(|a, b| a.0.eq_ignore_ascii_case(&b.0));
        raw
    }

    fn wrong(&mut self, field: &str, expected: &str) {
        self.problems
            .push(format!("field `{field}` is not {expected}; ignored"));
    }

    fn text(&mut self, field: &str, value: &Value) -> Option<String> {
        match value {
            Value::Null => None,
            Value::String(text) => Some(text.trim().to_string()).filter(|text| !text.is_empty()),
            _ => {
                self.wrong(field, "a text");
                None
            }
        }
    }

    fn id(&mut self, field: &str, value: &Value) -> Option<String> {
        match value {
            // Older entries have the bare number.
            Value::Number(number) => Some(format!("mdb-{number}")),
            _ => self.text(field, value),
        }
    }

    fn flag(&mut self, field: &str, value: &Value) -> bool {
        match value {
            Value::Bool(flag) => *flag,
            Value::Null => false,
            Value::String(text) if text == "true" => true,
            Value::String(text) if text == "false" => false,
            _ => {
                self.wrong(field, "true or false");
                false
            }
        }
    }

    fn number(&mut self, field: &str, value: &Value) -> Option<u32> {
        let number = value.as_u64().and_then(|number| u32::try_from(number).ok());
        if number.is_none() && !value.is_null() {
            self.wrong(field, "a whole number");
        }
        number
    }

    fn names(&mut self, field: &str, value: &Value) -> Vec<String> {
        let Some(list) = value.as_array() else {
            self.wrong(field, "a list");
            return Vec::new();
        };
        let names = list
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect::<Vec<_>>();
        if names.len() != list.len() {
            self.wrong(field, "a list of texts");
        }
        names
    }

    fn headers(&mut self, value: &Value, raw: &mut RawSource) {
        let Some(headers) = value.as_object() else {
            self.wrong("headers", "an object");
            return;
        };
        for (name, value) in headers {
            if let Some(value) = self.text(&format!("headers.{name}"), value) {
                raw.headers.push((name.clone(), value));
            }
        }
    }

    fn http_options(&mut self, value: &Value, raw: &mut RawSource) {
        let Some(options) = value.as_object() else {
            self.wrong("http-options", "an object");
            return;
        };
        for (option, value) in options {
            match option.as_str() {
                "headers" => self.headers(value, raw),
                "fetch-interval-days" => raw.min_interval_days = self.number(option, value),
                "ignore-tls-errors" => raw.ignore_tls_errors = self.flag(option, value),
                "method" => raw.method = self.text(option, value),
                unknown => self
                    .problems
                    .push(format!("unknown field `http-options.{unknown}`")),
            }
        }
    }

    fn license(&mut self, value: &Value) -> FeedLicense {
        let mut license = FeedLicense::default();
        let Some(fields) = value.as_object() else {
            self.wrong("license", "an object");
            return license;
        };
        let (mut publisher, mut publisher_url) = (None, None);
        for (field, value) in fields {
            let full = format!("license.{field}");
            match field.as_str() {
                "spdx-identifier" => license.spdx = self.text(&full, value),
                "url" => license.url = self.text(&full, value),
                "publisher" => publisher = self.text(&full, value),
                "publisher-url" => publisher_url = self.text(&full, value),
                "attribution-text" | "attribution_text" => {
                    license.attribution_text = self.text(&full, value);
                }
                unknown => self
                    .problems
                    .push(format!("unknown field `license.{unknown}`")),
            }
        }
        license.publisher = publisher.map(|name| Attribution {
            name,
            url: publisher_url,
        });
        license
    }
}
