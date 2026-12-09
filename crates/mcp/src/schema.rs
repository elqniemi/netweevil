//! A validator for the JSON Schema subset that the tool schemas use.
//!
//! Tool inputs are checked against the tool's `inputSchema` before the tool
//! runs, so a wrong argument gives one message that names the field and says
//! what is accepted. The tests check tool outputs against the `outputSchema`
//! with the same code. Supported keywords: `type`, `properties`, `required`,
//! `additionalProperties` (boolean), `items`, `enum`, `minimum`, `maximum`,
//! `minItems`, `maxItems`, `anyOf`.

use serde_json::Value;

/// Returns every violation as `path: problem`. Empty means valid.
pub(crate) fn validate(schema: &Value, value: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    check(schema, value, "", &mut problems);
    problems
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn matches_type(expected: &str, value: &Value) -> bool {
    match expected {
        "integer" => value
            .as_f64()
            .is_some_and(|number| number.fract() == 0.0 && value.is_number()),
        "number" => value.is_number(),
        other => type_name(value) == other,
    }
}

fn label(path: &str) -> &str {
    if path.is_empty() { "arguments" } else { path }
}

fn check(schema: &Value, value: &Value, path: &str, problems: &mut Vec<String>) {
    let Some(schema) = schema.as_object() else {
        return;
    };
    if let Some(options) = schema.get("anyOf").and_then(Value::as_array) {
        let matched = options
            .iter()
            .any(|option| validate_quiet(option, value, path));
        if !matched {
            let expected = schema
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("one of the accepted forms");
            problems.push(format!(
                "{}: {} is not accepted here; expected {expected}",
                label(path),
                preview(value)
            ));
        }
        return;
    }
    if let Some(expected) = schema.get("type") {
        let allowed: Vec<&str> = match expected {
            Value::String(name) => vec![name.as_str()],
            Value::Array(names) => names.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        if !allowed.is_empty() && !allowed.iter().any(|name| matches_type(name, value)) {
            problems.push(format!(
                "{}: expected {}, got {} ({})",
                label(path),
                allowed.join(" or "),
                type_name(value),
                preview(value)
            ));
            return;
        }
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        let names = allowed
            .iter()
            .map(|item| match item {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        problems.push(format!(
            "{}: {} is not one of: {names}",
            label(path),
            preview(value)
        ));
    }
    if let Some(number) = value.as_f64() {
        if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64)
            && number < minimum
        {
            problems.push(format!(
                "{}: {number} is below the minimum {minimum}",
                label(path)
            ));
        }
        if let Some(maximum) = schema.get("maximum").and_then(Value::as_f64)
            && number > maximum
        {
            problems.push(format!(
                "{}: {number} is above the maximum {maximum}",
                label(path)
            ));
        }
    }
    if let Some(items) = value.as_array() {
        if let Some(minimum) = schema.get("minItems").and_then(Value::as_u64)
            && (items.len() as u64) < minimum
        {
            problems.push(format!(
                "{}: needs at least {minimum} item(s), got {}",
                label(path),
                items.len()
            ));
        }
        if let Some(maximum) = schema.get("maxItems").and_then(Value::as_u64)
            && (items.len() as u64) > maximum
        {
            problems.push(format!(
                "{}: accepts at most {maximum} items, got {}",
                label(path),
                items.len()
            ));
        }
        if let Some(item_schema) = schema.get("items") {
            for (index, item) in items.iter().enumerate() {
                // One bad item is enough to explain the problem.
                if problems.len() >= 8 {
                    break;
                }
                check(item_schema, item, &format!("{path}[{index}]"), problems);
            }
        }
    }
    if let Some(object) = value.as_object() {
        let properties = schema.get("properties").and_then(Value::as_object);
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for name in required.iter().filter_map(Value::as_str) {
                if !object.contains_key(name) {
                    problems.push(format!("{}: missing required field `{name}`", label(path)));
                }
            }
        }
        let closed = schema.get("additionalProperties") == Some(&Value::Bool(false));
        for (name, item) in object {
            let child = if path.is_empty() {
                name.clone()
            } else {
                format!("{path}.{name}")
            };
            match properties.and_then(|properties| properties.get(name)) {
                Some(property) => check(property, item, &child, problems),
                None if closed => {
                    let known = properties
                        .map(|properties| properties.keys().cloned().collect::<Vec<_>>())
                        .unwrap_or_default();
                    let hint = closest(name, &known)
                        .map(|near| format!(" Did you mean `{near}`?"))
                        .unwrap_or_default();
                    problems.push(format!(
                        "{child}: unknown field.{hint} Accepted fields: {}",
                        known.join(", ")
                    ));
                }
                None => {}
            }
        }
    }
}

fn validate_quiet(schema: &Value, value: &Value, path: &str) -> bool {
    let mut problems = Vec::new();
    check(schema, value, path, &mut problems);
    problems.is_empty()
}

fn preview(value: &Value) -> String {
    let text = value.to_string();
    if text.chars().count() > 60 {
        format!("{}…", text.chars().take(60).collect::<String>())
    } else {
        text
    }
}

/// The known name nearest to `name`, when it is near enough to be a typo.
pub(crate) fn closest<'a>(name: &str, known: &'a [String]) -> Option<&'a str> {
    known
        .iter()
        .map(|candidate| (edit_distance(name, candidate), candidate))
        .filter(|(distance, candidate)| {
            *distance <= 3.max(candidate.len() / 3)
                || candidate.contains(name)
                || name.contains(candidate.as_str())
        })
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, candidate)| candidate.as_str())
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, left) in a.iter().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, right) in b.iter().enumerate() {
            let current = row[j + 1];
            row[j + 1] = if left == right {
                previous
            } else {
                1 + previous.min(row[j]).min(row[j + 1])
            };
            previous = current;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::validate;

    #[test]
    fn reports_missing_unknown_and_wrong_type() {
        let schema = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["origin"],
            "properties": {
                "origin": {"type": "array", "minItems": 2, "items": {"type": "number"}},
                "detail": {"type": "string", "enum": ["concise", "detailed"]},
                "count": {"type": "integer", "minimum": 1, "maximum": 5}
            }
        });
        assert!(validate(&schema, &json!({"origin": [6.5, 53.2]})).is_empty());
        let problems = validate(
            &schema,
            &json!({"orgin": [1, 2], "detail": "full", "count": 9}),
        );
        let text = problems.join("\n");
        assert!(text.contains("missing required field `origin`"), "{text}");
        assert!(text.contains("Did you mean `origin`?"), "{text}");
        assert!(text.contains("is not one of: concise, detailed"), "{text}");
        assert!(text.contains("above the maximum 5"), "{text}");
        let problems = validate(&schema, &json!({"origin": ["a", 2], "count": 1.5}));
        let text = problems.join("\n");
        assert!(
            text.contains("origin[0]: expected number, got string"),
            "{text}"
        );
        assert!(text.contains("count: expected integer"), "{text}");
    }

    #[test]
    fn any_of_accepts_each_form() {
        let schema = json!({
            "description": "[lon, lat] or {lon, lat}",
            "anyOf": [
                {"type": "array", "minItems": 2, "maxItems": 3, "items": {"type": "number"}},
                {"type": "object", "required": ["lon", "lat"]},
                {"type": "string"}
            ]
        });
        assert!(validate(&schema, &json!([6.5, 53.2])).is_empty());
        assert!(validate(&schema, &json!({"lon": 6.5, "lat": 53.2})).is_empty());
        let problems = validate(&schema, &json!(12));
        assert!(problems[0].contains("expected [lon, lat] or {lon, lat}"));
    }
}
