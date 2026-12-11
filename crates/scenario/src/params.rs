//! Parameters: `"${name}"` in a change list takes a value.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::{Parameter, ParameterValues, Result, ScenarioError};

/// The values of a part's parameters: the defaults, then each layer of
/// `given` in order. Names that the part does not declare are ignored here;
/// the caller checks them.
pub fn parameter_values<'a>(
    declared: &BTreeMap<String, Parameter>,
    given: impl IntoIterator<Item = &'a ParameterValues>,
) -> Result<ParameterValues> {
    let mut values = declared
        .iter()
        .filter(|(_, parameter)| !parameter.default.is_null())
        .map(|(name, parameter)| (name.clone(), parameter.default.clone()))
        .collect::<ParameterValues>();
    for layer in given {
        for (name, value) in layer {
            if declared.contains_key(name) {
                values.insert(name.clone(), value.clone());
            }
        }
    }
    for (name, value) in &values {
        let parameter = &declared[name];
        if let Some(number) = value.as_f64()
            && (parameter.min.is_some_and(|min| number < min)
                || parameter.max.is_some_and(|max| number > max))
        {
            return Err(ScenarioError::invalid(format!(
                "parameter '{name}' is {number}, outside its limits"
            )));
        }
    }
    Ok(values)
}

/// `value` with every `${name}` replaced. A string that is only a
/// parameter takes the value with its type.
pub fn substitute(value: &Value, values: &ParameterValues) -> Result<Value> {
    Ok(match value {
        Value::String(text) if text.contains("${") => substitute_text(text, values)?,
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| substitute(item, values))
                .collect::<Result<_>>()?,
        ),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, item)| Ok((key.clone(), substitute(item, values)?)))
                .collect::<Result<_>>()?,
        ),
        other => other.clone(),
    })
}

fn substitute_text(text: &str, values: &ParameterValues) -> Result<Value> {
    let lookup = |name: &str| {
        values
            .get(name)
            .ok_or_else(|| ScenarioError::invalid(format!("parameter '{name}' has no value")))
    };
    if let Some(name) = text
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
        .filter(|name| !name.contains('}'))
    {
        return lookup(name).cloned();
    }
    let mut result = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let Some(length) = rest[start..].find('}') else {
            break;
        };
        result.push_str(&rest[..start]);
        match lookup(&rest[start + 2..start + length])? {
            Value::String(value) => result.push_str(value),
            value => result.push_str(&value.to_string()),
        }
        rest = &rest[start + length + 1..];
    }
    result.push_str(rest);
    Ok(Value::String(result))
}

/// The parameter names that `value` uses.
pub fn used_parameters(value: &Value, names: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => {
            let mut rest = text.as_str();
            while let Some(start) = rest.find("${") {
                let Some(length) = rest[start..].find('}') else {
                    break;
                };
                names.insert(rest[start + 2..start + length].to_string());
                rest = &rest[start + length + 1..];
            }
        }
        Value::Array(items) => items.iter().for_each(|item| used_parameters(item, names)),
        Value::Object(object) => object
            .values()
            .for_each(|item| used_parameters(item, names)),
        _ => {}
    }
}
