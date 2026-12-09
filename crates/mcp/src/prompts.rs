//! MCP prompts: short, parameterized task starters for common analyses.

use serde_json::{Value, json};

use crate::protocol::RpcError;

struct Prompt {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    /// `(name, description, required)`.
    arguments: &'static [(&'static str, &'static str, bool)],
    /// The text; `{name}` is replaced by the argument.
    template: &'static str,
}

const PROMPTS: [Prompt; 4] = [
    Prompt {
        name: "compare_travel_modes",
        title: "Compare travel modes between two places",
        description: "Routes between two points with every loaded travel mode and compares time and distance.",
        arguments: &[
            ("origin", "Start as `lon,lat`.", true),
            ("destination", "End as `lon,lat`.", true),
        ],
        template: "Compare the ways to travel from {origin} to {destination} with NetWeevil.\n\
                   1. Call `describe_workspace` and note the loaded profiles and whether a transit feed is loaded.\n\
                   2. Call `route` once per travel mode (profile). When a transit feed is loaded, also call `transit_trip`.\n\
                   3. Give one table: mode, travel time in minutes, distance in km. State the profile id behind each row.\n\
                   4. Say which mode is fastest and note anything that limits the comparison (no traffic data, transit service window).",
    },
    Prompt {
        name: "catchment_analysis",
        title: "Catchment of a location",
        description: "Finds what can be reached from a point within time limits and describes the area.",
        arguments: &[
            ("location", "The centre as `lon,lat`.", true),
            (
                "minutes",
                "Time limits in minutes, comma-separated. Default `5,10,15`.",
                false,
            ),
            (
                "mode",
                "Travel mode or profile id. Default: the default profile.",
                false,
            ),
        ],
        template: "Analyse the catchment of the location {location} with NetWeevil.\n\
                   1. Call `describe_workspace` to check that the point is inside the dataset bounds.\n\
                   2. Call `service_area` for the limits {minutes} minutes with profile `{mode}` (leave the profile out when it is `default`).\n\
                   3. Report the area in km2 per limit and how the area grows between limits.\n\
                   4. If points of interest are given later, use `accessibility` to count the ones inside each limit.\n\
                   Keep geometry out of the answer; give the path of the GeoJSON result file instead.",
    },
    Prompt {
        name: "site_selection",
        title: "Choose facility sites",
        description: "Picks facility locations from candidates so that demand points are served best.",
        arguments: &[
            (
                "candidates_file",
                "File with candidate sites (GeoJSON points or CSV with lon, lat, id).",
                true,
            ),
            (
                "demand_file",
                "File with demand points; a `weight` column or property is the demand.",
                true,
            ),
            ("facility_count", "How many sites to choose.", true),
        ],
        template: "Choose {facility_count} facility site(s) with NetWeevil.\n\
                   Candidates: `{candidates_file}`. Demand: `{demand_file}`.\n\
                   1. Call `describe_workspace` and pick the profile that matches how customers travel.\n\
                   2. Call `location_allocation` with objective `minimize_travel_time`, then with `maximize_coverage` and a sensible time limit.\n\
                   3. Compare the two solutions: chosen sites, mean and worst travel time, share of demand covered.\n\
                   4. Recommend one solution and state the assumptions (profile, time limit, demand weights).",
    },
    Prompt {
        name: "delivery_round",
        title: "Plan a delivery round",
        description: "Orders a list of stops into the shortest round for one vehicle.",
        arguments: &[
            (
                "stops_file",
                "File with the stops (GeoJSON points or CSV with lon, lat, id).",
                true,
            ),
            ("depot", "Start and end as `lon,lat`.", true),
        ],
        template: "Plan a delivery round with NetWeevil. Depot: {depot}. Stops: `{stops_file}`.\n\
                   1. Call `optimize_trip` with the depot as start and end and the stops from the file.\n\
                   2. Report the stop order, the total distance in km and the total driving time.\n\
                   3. List stops that did not attach to the road network, if any, and say how to fix them.\n\
                   4. If the round has capacities, time windows or several vehicles and the tool `solve_vrp` is offered, use it instead.",
    },
];

pub(crate) fn list() -> Value {
    Value::Array(
        PROMPTS
            .iter()
            .map(|prompt| {
                json!({
                    "name": prompt.name,
                    "title": prompt.title,
                    "description": prompt.description,
                    "arguments": prompt.arguments.iter().map(|(name, description, required)| {
                        json!({"name": name, "description": description, "required": required})
                    }).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

pub(crate) fn get(params: &Value) -> Result<Value, RpcError> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("prompts/get needs `name`"))?;
    let prompt = PROMPTS
        .iter()
        .find(|prompt| prompt.name == name)
        .ok_or_else(|| {
            RpcError::invalid_params(format!(
                "Unknown prompt: {name}. Prompts: {}",
                PROMPTS
                    .iter()
                    .map(|prompt| prompt.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;
    let mut text = prompt.template.to_string();
    for (argument, _, required) in prompt.arguments {
        let value = params
            .get("arguments")
            .and_then(|arguments| arguments.get(*argument))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let value = match (value, *required, *argument) {
            (Some(value), _, _) => value,
            (None, true, _) => {
                return Err(RpcError::invalid_params(format!(
                    "Prompt `{name}` needs the argument `{argument}`"
                )));
            }
            (None, false, "minutes") => "5, 10, 15",
            (None, false, _) => "default",
        };
        text = text.replace(&format!("{{{argument}}}"), value);
    }
    Ok(json!({
        "description": prompt.description,
        "messages": [{"role": "user", "content": {"type": "text", "text": text}}],
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{get, list};

    #[test]
    fn fills_arguments_and_defaults() {
        let prompt =
            get(&json!({"name": "catchment_analysis", "arguments": {"location": "6.56,53.21"}}))
                .unwrap();
        let text = prompt["messages"][0]["content"]["text"].as_str().unwrap();
        assert!(text.contains("6.56,53.21") && text.contains("5, 10, 15 minutes"));
        assert!(!text.contains('{'));
    }

    #[test]
    fn missing_required_argument_and_unknown_prompt_are_invalid_params() {
        assert_eq!(
            get(&json!({"name": "catchment_analysis"}))
                .unwrap_err()
                .code,
            -32602
        );
        assert_eq!(get(&json!({"name": "nope"})).unwrap_err().code, -32602);
        assert_eq!(list().as_array().unwrap().len(), 4);
    }
}
