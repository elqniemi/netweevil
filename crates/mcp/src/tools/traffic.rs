//! `update_live_traffic`: live speeds and closures. A write tool.

use serde_json::{Value, json};

use crate::input::{copy_fields, flag, object_schema};
use crate::output::out_schema;
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

pub(crate) fn tool() -> Tool {
    let observation = json!({
        "speed_kph": {"type": "number", "minimum": 0, "description": "Observed speed in km/h. It replaces the historical speed and the profile speed."},
        "closed": {"type": "boolean", "description": "Close the road. Default false."},
        "clear": {"type": "boolean", "description": "Remove the live state instead of setting one."},
        "ttl_s": {"type": "number", "minimum": 1, "description": "Validity in seconds. The default is 900."},
        "expires_at": {"type": "string", "description": "RFC 3339 end of validity, instead of `ttl_s`."}
    });
    let mut feature = observation.clone();
    feature["feature_id"] = json!({"type": "integer", "description": "Source feature id (OSM way id). `locate` returns it for the road at a point."});
    feature["direction"] = json!({"type": "string", "enum": ["forward", "backward", "both"], "description": "Relative to the source geometry. Default both."});
    let mut cells = observation;
    cells["cells"] = json!({"type": "array", "minItems": 1, "items": {"type": "string"}, "description": "H3 cell ids. Every motorized road with an edge midpoint in a cell is covered."});
    cells["road_classes"] = json!({"type": "array", "items": {"type": "string"}, "description": "Limit the update to these road classes, for example `motorway`, `primary`. Empty covers all."});
    Tool {
        name: "update_live_traffic",
        title: "Set or clear live traffic",
        description: "Changes the live traffic state that time-dependent routing uses: an \
                      observed speed or a closure for single roads (`updates`) or for every \
                      motorized road in H3 cells (`cell_updates`). Entries expire after `ttl_s` \
                      (900 s by default). `clear_all` removes every live entry. The state is in \
                      memory only and affects all clients of this server. A route sees an entry \
                      when it has a `departure_time` inside the validity of the entry. The \
                      call returns when the change is published.",
        input_schema: object_schema(
            &[],
            json!({
                "updates": {"type": "array", "maxItems": 5000, "items": {"type": "object", "required": ["feature_id"], "additionalProperties": false, "properties": feature}},
                "cell_updates": {"type": "array", "maxItems": 500, "items": {"type": "object", "required": ["cells"], "additionalProperties": false, "properties": cells}},
                "replace": {"type": "boolean", "description": "Replace all live entries with these. Default false: merge."},
                "clear_all": {"type": "boolean", "description": "Remove every live entry. Do not combine with updates."}
            }),
        ),
        output_schema: out_schema(json!({
            "accepted": {"type": ["integer", "null"], "description": "Number of road updates in the published change. A cell update gives one per road and direction."},
            "live_entry_count": {"type": ["integer", "null"], "description": "Live entries after the change."},
            "active_entry_count": {"type": ["integer", "null"], "description": "Entries that are valid now."},
            "version": {"type": ["integer", "null"], "description": "Version of the live state."}
        })),
        access: Access::Write,
        idempotent: true,
        requires_route: None,
        run,
    }
}

fn run(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let has_updates = ["updates", "cell_updates"]
            .iter()
            .any(|key| args[*key].as_array().is_some_and(|rows| !rows.is_empty()));
        let reply = if flag(&args, "clear_all") {
            if has_updates {
                return Err(ToolError::new(
                    "`clear_all` removes every live entry; do not combine it with `updates` or \
                     `cell_updates`. To replace the entries, send the updates with `replace: true`.",
                ));
            }
            ctx.api("DELETE", "/v1/traffic/live?wait=true", None)
                .await?
        } else {
            if !has_updates {
                return Err(ToolError::new(
                    "Nothing to change: pass `updates` (roads by feature id), `cell_updates` \
                     (H3 cells) or `clear_all: true`.",
                ));
            }
            let mut body = serde_json::Map::new();
            copy_fields(&args, &mut body, &["updates", "cell_updates", "replace"]);
            ctx.api(
                "POST",
                "/v1/traffic/live?wait=true",
                Some(&Value::Object(body)),
            )
            .await?
        };
        // With `wait=true` the reply is the report of the published state.
        let cleared = flag(&args, "clear_all");
        let updates = reply["update_count"].as_u64();
        let entries = reply["entry_count"].as_u64();
        let active = reply["active_entry_count"].as_u64();
        let count = |value: Option<u64>| value.map_or("?".to_string(), |value| value.to_string());
        let mut out = json!({
            "summary": if cleared {
                format!("Live traffic cleared. {} live entries remain.", count(entries))
            } else {
                format!(
                    "{} road update(s) published. {} live entries, {} active now.",
                    count(updates),
                    count(entries),
                    count(active)
                )
            },
            "accepted": updates,
            "live_entry_count": entries,
            "active_entry_count": active,
            "version": reply["version"],
        });
        if !cleared && updates == Some(0) {
            out["hint"] = json!(
                "No update matched a road. `feature_id` is the OSM way id of a road in the \
                 dataset; `locate` returns it for the road nearest to a point."
            );
        } else if !cleared {
            out["hint"] = json!(
                "A route sees an entry only when its `departure_time` is inside the validity \
                 of the entry (now until `ttl_s` or `expires_at`)."
            );
        }
        Ok(ToolOutput::new(out))
    })
}
