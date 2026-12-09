//! Shared tool outputs: units, the common result envelope, size limits and
//! the result files that hold what does not fit in a response.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::server::HARD_RESPONSE_CHAR_CAP;
use crate::tools::{Tool, ToolOutput};

/// URI prefix of the result files as MCP resources.
pub(crate) const RESULT_URI_PREFIX: &str = "netweevil://results/";
/// The result directory keeps this many files; older ones are removed.
const MAX_RESULT_FILES: usize = 200;

/// A file that a tool wrote, offered as an MCP resource.
#[derive(Debug, Clone)]
pub(crate) struct ResourceLink {
    pub(crate) uri: String,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) mime_type: &'static str,
    pub(crate) path: String,
    pub(crate) bytes: usize,
}

impl ResourceLink {
    fn content_block(&self) -> Value {
        json!({
            "type": "resource_link",
            "uri": self.uri,
            "name": self.name,
            "description": self.description,
            "mimeType": self.mime_type,
        })
    }

    fn file_entry(&self) -> Value {
        json!({
            "uri": self.uri,
            "path": self.path,
            "bytes": self.bytes,
            "mime_type": self.mime_type,
            "description": self.description,
        })
    }
}

/// Writes result files under `.netweevil/agent/results/`.
pub(crate) struct ResultStore {
    pub(crate) dir: PathBuf,
    counter: AtomicU64,
}

impl ResultStore {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            counter: AtomicU64::new(0),
        }
    }

    /// Writes `value` as a JSON or GeoJSON file. `None` when the directory
    /// cannot be written; the caller then leaves the content out.
    pub(crate) fn write(
        &self,
        tool: &str,
        geojson: bool,
        value: &Value,
        description: &str,
    ) -> Option<ResourceLink> {
        fs::create_dir_all(&self.dir).ok()?;
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        let number = self.counter.fetch_add(1, Ordering::Relaxed) + 1;
        let extension = if geojson { "geojson" } else { "json" };
        let name = format!(
            "{tool}-{seconds}-{}-{number}.{extension}",
            std::process::id()
        );
        let bytes = serde_json::to_vec(value).ok()?;
        let path = self.dir.join(&name);
        fs::write(&path, &bytes).ok()?;
        self.prune();
        Some(ResourceLink {
            uri: format!("{RESULT_URI_PREFIX}{name}"),
            name,
            description: description.to_string(),
            mime_type: if geojson {
                "application/geo+json"
            } else {
                "application/json"
            },
            path: path.display().to_string(),
            bytes: bytes.len(),
        })
    }

    fn prune(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut files = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let modified = entry.metadata().ok()?.modified().ok()?;
                Some((modified, entry.path()))
            })
            .collect::<Vec<_>>();
        if files.len() <= MAX_RESULT_FILES {
            return;
        }
        files.sort();
        let excess = files.len() - MAX_RESULT_FILES;
        for (_, path) in files.into_iter().take(excess) {
            let _ = fs::remove_file(path);
        }
    }

    /// Builds the `CallToolResult`: the structured content, the same content
    /// as compact JSON text for clients that read only text, and a resource
    /// link for each file.
    pub(crate) fn finish(&self, tool: &Tool, mut output: ToolOutput) -> Value {
        if !output.links.is_empty()
            && let Some(object) = output.structured.as_object_mut()
        {
            object.insert(
                "files".to_string(),
                Value::Array(output.links.iter().map(ResourceLink::file_entry).collect()),
            );
        }
        let mut text = output.structured.to_string();
        if text.len() > HARD_RESPONSE_CHAR_CAP {
            // A tool let too much through. Keep the summary and move the
            // rest to a file so the context is not flooded.
            let link = self.write(
                tool.name,
                false,
                &output.structured,
                "Full result of a response that was too large to return",
            );
            let mut small = Map::new();
            small.insert("summary".to_string(), output.structured["summary"].clone());
            small.insert("truncated".to_string(), Value::Bool(true));
            small.insert(
                "hint".to_string(),
                Value::String(format!(
                    "The result had {} characters, above the limit of {HARD_RESPONSE_CHAR_CAP}. \
                     The full result is in the file below. Ask for fewer items, a smaller area \
                     or `detail: \"concise\"` to get the result inline.",
                    text.len()
                )),
            );
            output.links.extend(link);
            small.insert(
                "files".to_string(),
                Value::Array(output.links.iter().map(ResourceLink::file_entry).collect()),
            );
            output.structured = Value::Object(small);
            text = output.structured.to_string();
        }
        let mut content = vec![json!({"type": "text", "text": text})];
        content.extend(output.links.iter().map(ResourceLink::content_block));
        json!({
            "content": content,
            "structuredContent": output.structured,
            "isError": false,
        })
    }
}

/// The output schema of a tool: `summary` plus the tool's own fields. Every
/// result can also have `warnings`, `truncated`, `hint` and `files`; the
/// server instructions describe them once, so the schemas do not repeat
/// them.
pub(crate) fn out_schema(properties: Value) -> Value {
    let mut all = Map::new();
    all.insert("summary".to_string(), json!({"type": "string"}));
    if let Value::Object(properties) = properties {
        all.extend(properties);
    }
    json!({
        "type": "object",
        "required": ["summary"],
        "properties": all,
    })
}

/// Rounds to `digits` decimals.
pub(crate) fn round(value: f64, digits: i32) -> f64 {
    let factor = 10f64.powi(digits);
    (value * factor).round() / factor
}

/// `850 m`, `12.4 km`.
pub(crate) fn distance_text(metres: f64) -> String {
    if metres < 1000.0 {
        format!("{} m", metres.round())
    } else if metres < 100_000.0 {
        format!("{:.1} km", metres / 1000.0)
    } else {
        format!("{:.0} km", metres / 1000.0)
    }
}

/// `45 s`, `12.5 min`, `1 h 05 min`.
pub(crate) fn duration_text(seconds: f64) -> String {
    if seconds < 60.0 {
        format!("{} s", seconds.round())
    } else if seconds < 3600.0 {
        format!("{:.1} min", seconds / 60.0)
    } else {
        let total_minutes = (seconds / 60.0).round() as u64;
        format!("{} h {:02} min", total_minutes / 60, total_minutes % 60)
    }
}

/// Keeps the leading rows that fit in `budget_chars`. Returns the kept rows
/// and the number left out.
pub(crate) fn fit_rows(rows: Vec<Value>, budget_chars: usize) -> (Vec<Value>, usize) {
    let total = rows.len();
    let mut used = 0;
    let mut kept = Vec::new();
    for row in rows {
        let size = row.to_string().len() + 1;
        if used + size > budget_chars && !kept.is_empty() {
            break;
        }
        used += size;
        kept.push(row);
    }
    let omitted = total - kept.len();
    (kept, omitted)
}

/// Rounds every coordinate of a `[lon, lat(, z)]` list to 5 decimals (about
/// one metre) and drops `z`, to keep inline geometry small.
pub(crate) fn compact_line(geometry: &Value) -> Value {
    Value::Array(
        geometry
            .as_array()
            .map(|points| {
                points
                    .iter()
                    .map(|point| {
                        json!([
                            round(point[0].as_f64().unwrap_or(0.0), 5),
                            round(point[1].as_f64().unwrap_or(0.0), 5)
                        ])
                    })
                    .collect()
            })
            .unwrap_or_default(),
    )
}

/// Removes entries with a `null` value, recursively one level, from an
/// object. Keeps rows short.
pub(crate) fn drop_nulls(mut value: Value) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.retain(|_, item| !item.is_null());
    }
    value
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{distance_text, duration_text, fit_rows};

    #[test]
    fn formats_units() {
        assert_eq!(distance_text(850.4), "850 m");
        assert_eq!(distance_text(12_440.0), "12.4 km");
        assert_eq!(duration_text(45.2), "45 s");
        assert_eq!(duration_text(750.0), "12.5 min");
        assert_eq!(duration_text(3900.0), "1 h 05 min");
    }

    #[test]
    fn fits_rows_to_the_budget() {
        let rows = (0..100)
            .map(|n| json!({"n": n, "text": "x".repeat(20)}))
            .collect();
        let (kept, omitted) = fit_rows(rows, 400);
        assert!(kept.len() < 100 && kept.len() >= 5);
        assert_eq!(kept.len() + omitted, 100);
    }
}
