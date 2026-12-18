//! Protocol conformance tests. The REST API is a small stand-in router, so
//! the tests cover the MCP layer: both protocol eras, the tool list, tool
//! calls and their errors, resources, prompts, stdio with cancellation and
//! the HTTP transport rules.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::{get, post};
use netweevil_persist::WorkspacePaths;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tower::ServiceExt;

use crate::protocol::{
    META_CLIENT_CAPABILITIES, META_PROTOCOL_VERSION, META_SERVER_INFO, MODERN_VERSION,
};
use crate::server::{McpConfig, McpServer, Notifier};
use crate::{http_router, schema, stdio};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct Workspace {
    root: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "netweevil-mcp-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        Self { root }
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A stand-in for the REST router with the few routes the tests call.
fn fake_rest(with_vrp: bool) -> Router {
    let service = json!({
        "dataset_id": "demo",
        "default_profile_id": "car_v1",
        "loaded_profiles": [
            {"profile_id": "car_v1", "mode": "car", "label": "Car"},
            {"profile_id": "bike_v1", "mode": "bicycle", "label": "Bicycle"}
        ],
        "dataset": {"dataset_id": "demo", "topology_bounds": {"min_lon": 6.0, "min_lat": 53.0, "max_lon": 7.0, "max_lat": 54.0}},
        "transit_feeds": []
    });
    let mut router = Router::new()
        .route("/v1/service", get(move || { let service = service.clone(); async move { axum::Json(service) } }))
        .route("/v1/workspace", get(|| async { axum::Json(json!({"loaded": true, "datasets": [{"dataset_id": "demo"}], "profiles": [], "transit_feeds": [], "jobs": []})) }))
        .route("/v1/profiles", get(|| async { axum::Json(json!([{"profile_id": "car_v1"}])) }))
        .route("/v1/height", post(|| async { axum::Json(json!({"result": {"heights": [1.0, 3.5, 2.0]}, "service": {"vertical_datum": "NAP"}})) }))
        .route("/v1/demand/distribute", post(|| async { axum::Json(json!({"report": {"features": 2, "skipped": 0, "source_total": 1500.0, "output_total": 1500.0, "polygons_without_targets": 1, "targets_outside": 0}, "points": [{"id": "A", "lon": 6.5, "lat": 53.2, "weight": 300.0, "zone": "A"}, {"id": "B", "lon": 6.6, "lat": 53.3, "weight": 1200.0}]})) }))
        // A job that never finishes, for the cancellation test.
        .route("/v1/workspace/jobs/{job_id}", get(|| async { axum::Json(json!({"job_id": "j1", "kind": "import", "label": "Import", "state": "running", "stage": "parse", "message": "reading", "percent": 10.0, "started_at": "2026-01-01T00:00:00Z"})) }))
        .route("/v1/workspace/jobs", get(|| async { axum::Json(json!([])) }))
        .route("/openapi.yaml", get(|| async { "openapi: 3.1.0\npaths:\n  /v1/height:\n    post:\n      summary: Sample heights\n      requestBody:\n        content:\n          application/json:\n            schema:\n              $ref: '#/components/schemas/HeightRequest'\ncomponents:\n  schemas:\n    HeightRequest:\n      type: object\n      properties:\n        points:\n          type: array\n" }));
    if with_vrp {
        router = router.route(
            "/v1/vrp",
            post(|| async { axum::Json(json!({"routes": [], "unassigned": []})) }),
        );
    }
    router
}

fn server_with(config: McpConfig, with_vrp: bool) -> (McpServer, Workspace) {
    let workspace = Workspace::new();
    let paths = WorkspacePaths::discover(&workspace.root).unwrap();
    (
        McpServer::new(fake_rest(with_vrp), paths, config),
        workspace,
    )
}

fn server() -> (McpServer, Workspace) {
    server_with(McpConfig::default(), false)
}

fn modern(id: u64, method: &str, mut params: Value) -> Value {
    params["_meta"][META_PROTOCOL_VERSION] = json!(MODERN_VERSION);
    params["_meta"][META_CLIENT_CAPABILITIES] = json!({});
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn legacy(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

async fn ask(server: &McpServer, message: Value) -> Value {
    server
        .handle(message, Notifier::none())
        .await
        .response
        .expect("a request gets a response")
}

async fn call(server: &McpServer, name: &str, arguments: Value) -> Value {
    ask(
        server,
        modern(
            1,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        ),
    )
    .await
}

// --- Lifecycle: both protocol eras ---------------------------------------

#[tokio::test]
async fn discover_lists_versions_and_marks_the_result_complete() {
    let (server, _workspace) = server();
    let reply = ask(&server, modern(1, "server/discover", json!({}))).await;
    let result = &reply["result"];
    assert_eq!(result["supportedVersions"][0], MODERN_VERSION);
    assert!(
        result["supportedVersions"]
            .as_array()
            .unwrap()
            .contains(&json!("2025-11-25"))
    );
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["_meta"][META_SERVER_INFO]["name"], "netweevil");
    assert!(result["capabilities"]["tools"].is_object());
    assert!(
        result["instructions"]
            .as_str()
            .unwrap()
            .contains("describe_workspace")
    );
}

#[tokio::test]
async fn modern_requests_need_a_supported_version_and_client_capabilities() {
    let (server, _workspace) = server();
    let mut request = modern(1, "tools/list", json!({}));
    request["params"]["_meta"][META_PROTOCOL_VERSION] = json!("2031-01-01");
    let reply = ask(&server, request).await;
    assert_eq!(reply["error"]["code"], -32022);
    assert_eq!(reply["error"]["data"]["requested"], "2031-01-01");
    assert!(
        reply["error"]["data"]["supported"]
            .as_array()
            .unwrap()
            .contains(&json!(MODERN_VERSION))
    );

    let mut request = modern(2, "tools/list", json!({}));
    request["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove(META_CLIENT_CAPABILITIES);
    let reply = ask(&server, request).await;
    assert_eq!(reply["error"]["code"], -32602);
}

#[tokio::test]
async fn initialize_negotiates_a_legacy_version() {
    let (server, _workspace) = server();
    let reply = ask(&server, legacy(1, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}))).await;
    assert_eq!(reply["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(reply["result"]["serverInfo"]["name"], "netweevil");
    assert!(
        reply["result"].get("resultType").is_none(),
        "legacy results have no resultType"
    );
    // An unknown version gets the newest initialize-based revision.
    let reply = ask(
        &server,
        legacy(
            2,
            "initialize",
            json!({"protocolVersion": "1999-01-01", "capabilities": {}}),
        ),
    )
    .await;
    assert_eq!(reply["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(
        ask(&server, legacy(3, "ping", json!({}))).await["result"],
        json!({})
    );
}

#[tokio::test]
async fn notifications_get_no_response_and_bad_messages_get_errors() {
    let (server, _workspace) = server();
    let handled = server
        .handle(
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            Notifier::none(),
        )
        .await;
    assert!(handled.response.is_none());
    assert_eq!(
        ask(&server, legacy(1, "no/such/method", json!({}))).await["error"]["code"],
        -32601
    );
    assert_eq!(
        ask(&server, json!([legacy(1, "ping", json!({}))])).await["error"]["code"],
        -32600
    );
    assert_eq!(
        ask(&server, json!({"jsonrpc": "2.0", "id": 4})).await["error"]["code"],
        -32600
    );
}

// --- Tools ----------------------------------------------------------------

#[tokio::test]
async fn tool_list_is_well_formed_and_read_only_by_default() {
    let (server, _workspace) = server();
    let reply = ask(&server, modern(1, "tools/list", json!({}))).await;
    assert_eq!(reply["result"]["cacheScope"], "private");
    assert!(reply["result"]["ttlMs"].is_u64());
    let tools = reply["result"]["tools"].as_array().unwrap();
    let mut names = std::collections::BTreeSet::new();
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        assert!(names.insert(name), "duplicate tool {name}");
        assert!(
            name.len() <= 64
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit()),
            "{name}"
        );
        assert!(
            tool["description"].as_str().unwrap().len() > 80,
            "{name} needs a real description"
        );
        assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{name}");
        assert_eq!(tool["outputSchema"]["type"], "object", "{name}");
        assert_eq!(
            tool["outputSchema"]["required"],
            json!(["summary"]),
            "{name}"
        );
        let annotations = &tool["annotations"];
        assert_eq!(annotations["openWorldHint"], false, "{name}");
        // Without the hint a client assumes a tool that is not read-only
        // to be destructive.
        assert!(
            annotations["readOnlyHint"] == true || annotations["destructiveHint"] == false,
            "{name}: no destructive tool on a read-only server"
        );
        // Every property of the input has a description or is self-evident by type.
        for (property, schema) in tool["inputSchema"]["properties"].as_object().unwrap() {
            assert!(
                schema.get("type").is_some()
                    || schema.get("anyOf").is_some()
                    || schema.get("description").is_some(),
                "{name}.{property}"
            );
        }
    }
    for expected in [
        "describe_workspace",
        "route",
        "travel_matrix",
        "service_area",
        "transit_trip",
        "start_simulation",
        "h3_cells",
        "distribute_demand",
        "api_reference",
    ] {
        assert!(names.contains(expected), "{expected} is offered");
    }
    for write in [
        "import_dataset",
        "import_transit_feed",
        "activate_workspace",
        "update_live_traffic",
        "edit_h3_layer",
        "delete_workspace_item",
    ] {
        assert!(
            !names.contains(write),
            "{write} must not be offered without allow_write"
        );
    }
    assert!(
        !names.contains("solve_vrp"),
        "solve_vrp needs the /v1/vrp route"
    );
    // The whole list must stay small enough to sit in a model context.
    let text = serde_json::to_string(tools).unwrap();
    let size = text.len();
    assert!(size < 42_000, "tools/list has {size} characters");
    // Clients with a single-`type` schema dialect do not accept type arrays.
    assert!(
        !text.contains("\"type\":["),
        "a schema in tools/list has a type array"
    );
}

#[tokio::test]
async fn write_tools_and_route_dependent_tools_appear_when_enabled() {
    let config = McpConfig {
        allow_write: true,
        ..McpConfig::default()
    };
    let (server, _workspace) = server_with(config, true);
    let reply = ask(&server, modern(1, "tools/list", json!({}))).await;
    let tools = reply["result"]["tools"].as_array().unwrap();
    let find = |name: &str| {
        tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("{name} is offered"))
    };
    assert_eq!(find("import_dataset")["annotations"]["readOnlyHint"], false);
    assert_eq!(
        find("delete_workspace_item")["annotations"]["destructiveHint"],
        true
    );
    assert_eq!(
        find("call_api")["annotations"]["destructiveHint"],
        true,
        "with writes, call_api can delete"
    );
    assert_eq!(find("route")["annotations"]["readOnlyHint"], true);
    // `store_layer` of this tool replaces a column of a cell layer.
    assert_eq!(
        find("distribute_demand")["annotations"]["destructiveHint"],
        true
    );
    find("solve_vrp");
}

#[tokio::test]
async fn a_read_only_server_stores_no_cell_layer() {
    let features = json!({"type": "FeatureCollection", "features": []});
    let refused = |reply: &Value| {
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        reply["result"]["isError"] == true
            && text.contains("store_layer")
            && text.contains("--allow-write")
    };
    let store = json!({"features": features, "resolution": 9, "store_layer": {"layer_id": "x"}});
    let through_api = json!({"method": "POST", "path": "/v1/demand/distribute", "body": store});
    let (server, _workspace) = server();
    let reply = call(&server, "distribute_demand", store.clone()).await;
    assert!(refused(&reply), "{reply}");
    let reply = call(&server, "call_api", through_api.clone()).await;
    assert!(refused(&reply), "{reply}");
    // The same request without `store_layer` only computes.
    let reply = call(
        &server,
        "call_api",
        json!({"method": "POST", "path": "/v1/demand/distribute", "body": {"features": features}}),
    )
    .await;
    assert_eq!(reply["result"]["isError"], false, "{reply}");

    let config = McpConfig {
        allow_write: true,
        ..McpConfig::default()
    };
    let (server, _workspace) = server_with(config, false);
    for (tool, arguments) in [("distribute_demand", store), ("call_api", through_api)] {
        let reply = call(&server, tool, arguments).await;
        assert_eq!(reply["result"]["isError"], false, "{reply}");
    }
}

#[tokio::test]
async fn distributed_points_are_a_demand_file() {
    let (server, _workspace) = server();
    let reply = call(
        &server,
        "distribute_demand",
        json!({"features": {"type": "FeatureCollection", "features": []}}),
    )
    .await;
    let out = &reply["result"]["structuredContent"];
    assert_eq!(out["point_count"], 2);
    assert_eq!(out["largest"][0]["id"], "B");
    let path = out["files"][0]["path"].as_str().unwrap();
    let points = crate::files::read_points(&server.0, path, "d", 10).unwrap();
    assert_eq!(
        points
            .iter()
            .map(|point| (point.id.as_str(), point.weight))
            .collect::<Vec<_>>(),
        [("A", Some(300.0)), ("B", Some(1200.0))]
    );
}

#[tokio::test]
async fn tool_call_returns_structured_content_that_matches_the_output_schema() {
    let (server, _workspace) = server();
    let reply = call(
        &server,
        "elevation",
        json!({"points": [[6.5, 53.2], [6.6, 53.2], [6.7, 53.2]]}),
    )
    .await;
    let result = &reply["result"];
    assert_eq!(result["isError"], false);
    assert_eq!(result["resultType"], "complete");
    let structured = &result["structuredContent"];
    assert_eq!(structured["ascent_m"], 2.5);
    assert_eq!(structured["descent_m"], 1.5);
    assert!(
        structured["summary"]
            .as_str()
            .unwrap()
            .contains("ascent 2.5 m")
    );
    let tool = server
        .0
        .tools
        .iter()
        .find(|tool| tool.name == "elevation")
        .unwrap();
    assert_eq!(
        schema::validate(&tool.output_schema, structured),
        Vec::<String>::new()
    );
    // The text block is the same content for clients that read only text.
    let text: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(&text, structured);
}

#[tokio::test]
async fn tool_errors_say_what_to_change() {
    let (server, _workspace) = server();
    // Unknown tool: a protocol error with a suggestion.
    let reply = call(&server, "rout", json!({})).await;
    assert_eq!(reply["error"]["code"], -32602);
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Did you mean `route`")
    );
    // Wrong arguments: a tool result that the model can read and fix.
    let reply = call(
        &server,
        "route",
        json!({"origin": [6.5, 53.2], "destinaton": [6.6, 53.3]}),
    )
    .await;
    assert_eq!(reply["result"]["isError"], true);
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("destinaton") && text.contains("Did you mean `destination`"),
        "{text}"
    );
    assert!(
        text.contains("`destination` is required") || text.contains("missing"),
        "{text}"
    );
    // Swapped coordinates are explained with the dataset bounds.
    let reply = call(
        &server,
        "route",
        json!({"origin": [53.2, 6.5], "destination": [6.6, 53.3]}),
    )
    .await;
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        reply["result"]["isError"] == true && text.contains("swapped"),
        "{text}"
    );
    // A place name: there is no geocoder.
    let reply = call(
        &server,
        "route",
        json!({"origin": "Grote Markt", "destination": [6.6, 53.3]}),
    )
    .await;
    assert!(
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("no geocoder")
    );
    // A write tool on a read-only server.
    let reply = call(
        &server,
        "import_dataset",
        json!({"sources": ["a.osm.pbf"], "name": "a"}),
    )
    .await;
    assert_eq!(reply["result"]["isError"], true);
    assert!(
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("--allow-write")
    );
    // call_api refuses state changes on a read-only server.
    let reply = call(
        &server,
        "call_api",
        json!({"method": "DELETE", "path": "/v1/workspace/datasets/demo"}),
    )
    .await;
    assert_eq!(reply["result"]["isError"], true);
    assert!(
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("read-only")
    );
    // `arguments` must be an object.
    let reply = ask(
        &server,
        modern(1, "tools/call", json!({"name": "route", "arguments": [1]})),
    )
    .await;
    assert_eq!(reply["error"]["code"], -32602);
}

#[tokio::test]
async fn files_outside_the_workspace_are_refused() {
    // Only the Unix symlink check below uses `workspace`.
    #[cfg_attr(not(unix), allow(unused_variables))]
    let (server, workspace) = server();
    let outside =
        std::env::temp_dir().join(format!("netweevil-mcp-outside-{}.csv", std::process::id()));
    std::fs::write(&outside, "lon,lat\n6.5,53.2\n").unwrap();
    let reply = call(&server, "elevation", json!({"points": [[6.5, 53.2]]})).await;
    assert_eq!(reply["result"]["isError"], false);
    let reply = call(&server, "h3_cells", json!({"action": "aggregate_points", "resolution": 8, "points_file": outside.display().to_string()})).await;
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        reply["result"]["isError"] == true && text.contains("outside the workspace"),
        "{text}"
    );
    // A link inside the workspace that points outside is refused too.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, workspace.root.join("link.csv")).unwrap();
        let reply = call(
            &server,
            "h3_cells",
            json!({"action": "aggregate_points", "resolution": 8, "points_file": "link.csv"}),
        )
        .await;
        assert!(
            reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("outside the workspace")
        );
    }
    let reply = call(
        &server,
        "h3_cells",
        json!({"action": "aggregate_points", "resolution": 8, "points_file": "../../etc/passwd"}),
    )
    .await;
    assert_eq!(reply["result"]["isError"], true);
    let _ = std::fs::remove_file(outside);
}

#[tokio::test]
async fn api_reference_reads_operations_and_expands_schemas() {
    let (server, _workspace) = server();
    let reply = call(&server, "api_reference", json!({})).await;
    assert_eq!(
        reply["result"]["structuredContent"]["operations"][0],
        "POST /v1/height: Sample heights"
    );
    let reply = call(
        &server,
        "api_reference",
        json!({"operation": "POST /v1/height"}),
    )
    .await;
    let operation = &reply["result"]["structuredContent"]["operation"];
    assert_eq!(
        operation["request_schema"]["properties"]["points"]["type"],
        "array"
    );
    let reply = call(
        &server,
        "api_reference",
        json!({"operation": "POST /v1/heigth"}),
    )
    .await;
    assert!(
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Did you mean `/v1/height`")
    );
}

// --- Resources and prompts ---------------------------------------------------

#[tokio::test]
async fn resources_list_read_and_reject_unknown_uris() {
    let (server, workspace) = server();
    let results = workspace.root.join(".netweevil/agent/results");
    std::fs::create_dir_all(&results).unwrap();
    std::fs::write(
        results.join("route-1.geojson"),
        "{\"type\":\"FeatureCollection\",\"features\":[]}",
    )
    .unwrap();
    std::fs::write(workspace.root.join("secret.txt"), "secret").unwrap();

    let mut uris = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let params = cursor
            .as_ref()
            .map_or(json!({}), |cursor| json!({"cursor": cursor}));
        let reply = ask(&server, modern(1, "resources/list", params)).await;
        let result = &reply["result"];
        assert!(result["resources"].as_array().unwrap().len() <= 100);
        uris.extend(
            result["resources"]
                .as_array()
                .unwrap()
                .iter()
                .map(|resource| resource["uri"].as_str().unwrap().to_string()),
        );
        match result["nextCursor"].as_str() {
            Some(next) => cursor = Some(next.to_string()),
            None => break,
        }
    }
    for expected in [
        "netweevil://workspace",
        "netweevil://datasets/demo",
        "netweevil://profiles/car_v1",
        "netweevil://results/route-1.geojson",
        "netweevil://docs/guides/routing.md",
    ] {
        assert!(
            uris.iter().any(|uri| uri == expected),
            "{expected} is listed"
        );
    }

    let read = |uri: &str| ask(&server, modern(2, "resources/read", json!({"uri": uri})));
    let reply = read("netweevil://results/route-1.geojson").await;
    assert_eq!(
        reply["result"]["contents"][0]["mimeType"],
        "application/geo+json"
    );
    assert!(
        reply["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("FeatureCollection")
    );
    let reply = read("netweevil://docs/guides/routing.md").await;
    assert!(
        reply["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("# ")
    );
    let reply = read("netweevil://workspace").await;
    assert!(
        reply["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("demo")
    );

    for bad in [
        "netweevil://results/../../secret.txt",
        "netweevil://results/..%2F..%2Fsecret.txt",
        "netweevil://nothing",
        "file:///etc/passwd",
        "netweevil://docs/none.md",
    ] {
        let reply = read(bad).await;
        assert_eq!(reply["error"]["code"], -32602, "{bad}");
        assert_eq!(reply["error"]["data"]["uri"], bad);
    }
    let reply = ask(&server, modern(3, "resources/list", json!({"cursor": "x"}))).await;
    assert_eq!(reply["error"]["code"], -32602);
    let reply = ask(&server, modern(4, "resources/templates/list", json!({}))).await;
    assert!(
        reply["result"]["resourceTemplates"]
            .as_array()
            .unwrap()
            .len()
            >= 4
    );
}

#[tokio::test]
async fn prompts_list_and_get() {
    let (server, _workspace) = server();
    let reply = ask(&server, modern(1, "prompts/list", json!({}))).await;
    assert!(
        reply["result"]["prompts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|prompt| prompt["name"] == "catchment_analysis")
    );
    let reply = ask(&server, modern(2, "prompts/get", json!({"name": "delivery_round", "arguments": {"stops_file": "stops.csv", "depot": "6.5,53.2"}}))).await;
    assert!(
        reply["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("stops.csv")
    );
    let reply = ask(
        &server,
        modern(3, "prompts/get", json!({"name": "delivery_round"})),
    )
    .await;
    assert_eq!(reply["error"]["code"], -32602);
}

// --- stdio: framing, progress and cancellation -------------------------------

async fn next(out: &mut mpsc::UnboundedReceiver<Value>) -> Value {
    tokio::time::timeout(Duration::from_secs(10), out.recv())
        .await
        .expect("a message arrives in time")
        .expect("the stream is open")
}

#[tokio::test]
async fn stdio_answers_requests_reports_progress_and_cancels() {
    let (server, _workspace) = server();
    let (line_tx, line_rx) = mpsc::unbounded_channel();
    let (out_tx, mut out) = mpsc::unbounded_channel();
    let task = tokio::spawn(stdio::run(server, line_rx, out_tx));

    line_tx.send("this is not json".to_string()).unwrap();
    assert_eq!(next(&mut out).await["error"]["code"], -32700);

    line_tx
        .send(legacy(1, "ping", json!({})).to_string())
        .unwrap();
    assert_eq!(next(&mut out).await["id"], 1);

    // A call that waits on a job that never finishes.
    let mut slow = modern(
        7,
        "tools/call",
        json!({"name": "job_status", "arguments": {"job_id": "j1", "wait_seconds": 600}}),
    );
    slow["params"]["_meta"]["progressToken"] = json!("p7");
    line_tx.send(slow.to_string()).unwrap();
    let progress = next(&mut out).await;
    assert_eq!(progress["method"], "notifications/progress");
    assert_eq!(progress["params"]["progressToken"], "p7");
    assert_eq!(progress["params"]["progress"], 1);
    assert!(
        progress["params"]["message"]
            .as_str()
            .unwrap()
            .contains("10%")
    );

    line_tx.send(json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7, "reason": "test"}}).to_string()).unwrap();
    // The cancelled request gets no response; the next request is answered.
    line_tx
        .send(legacy(8, "ping", json!({})).to_string())
        .unwrap();
    assert_eq!(next(&mut out).await["id"], 8);

    drop(line_tx);
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("the loop ends when stdin closes")
        .unwrap();
    while let Ok(message) = out.try_recv() {
        assert_ne!(message["id"], 7, "a cancelled request must not be answered");
    }
}

// --- Streamable HTTP ----------------------------------------------------------

async fn http_post(
    router: &Router,
    headers: &[(&str, &str)],
    body: String,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut request = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::HOST, "127.0.0.1:8080");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = router
        .clone()
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let response_headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        response_headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

const JSON: (&str, &str) = ("content-type", "application/json");
const ACCEPT: (&str, &str) = ("accept", "application/json, text/event-stream");
const VERSION: (&str, &str) = ("mcp-protocol-version", MODERN_VERSION);

#[tokio::test]
async fn http_modern_request_needs_matching_headers() {
    let (server, _workspace) = server();
    let router = http_router(server);
    let body = modern(1, "tools/list", json!({})).to_string();
    let (status, _, text) = http_post(
        &router,
        &[JSON, ACCEPT, VERSION, ("mcp-method", "tools/list")],
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let reply: Value = serde_json::from_str(&text).unwrap();
    assert!(reply["result"]["tools"].is_array());

    // No Mcp-Method header; a wrong one; a version that differs from the body.
    for headers in [
        vec![JSON, ACCEPT, VERSION],
        vec![JSON, ACCEPT, VERSION, ("mcp-method", "tools/call")],
        vec![
            JSON,
            ACCEPT,
            ("mcp-protocol-version", "2025-11-25"),
            ("mcp-method", "tools/list"),
        ],
    ] {
        let (status, _, text) = http_post(&router, &headers, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap()["error"]["code"],
            -32020,
            "{text}"
        );
    }
    // tools/call needs Mcp-Name with the tool name.
    let call = modern(
        2,
        "tools/call",
        json!({"name": "elevation", "arguments": {"points": [[6.5, 53.2]]}}),
    )
    .to_string();
    let (status, _, _) = http_post(
        &router,
        &[JSON, ACCEPT, VERSION, ("mcp-method", "tools/call")],
        call.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, text) = http_post(
        &router,
        &[
            JSON,
            ACCEPT,
            VERSION,
            ("mcp-method", "tools/call"),
            ("mcp-name", "elevation"),
        ],
        call,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["result"]["isError"],
        false
    );
    // Unknown method: 404 with -32601. Unsupported version: 400 with -32022.
    let unknown = modern(3, "no/such", json!({})).to_string();
    let (status, _, text) = http_post(
        &router,
        &[JSON, ACCEPT, VERSION, ("mcp-method", "no/such")],
        unknown,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["error"]["code"],
        -32601
    );
    let mut future = modern(4, "tools/list", json!({}));
    future["params"]["_meta"][META_PROTOCOL_VERSION] = json!("2031-01-01");
    let (status, _, text) = http_post(
        &router,
        &[
            JSON,
            ACCEPT,
            ("mcp-protocol-version", "2031-01-01"),
            ("mcp-method", "tools/list"),
        ],
        future.to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["error"]["code"],
        -32022
    );
}

#[tokio::test]
async fn http_legacy_handshake_notifications_and_methods() {
    let (server, _workspace) = server();
    let router = http_router(server);
    let init = legacy(1, "initialize", json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})).to_string();
    let (status, headers, text) = http_post(&router, &[JSON, ACCEPT], init).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers.get("mcp-session-id").is_none(),
        "the server keeps no sessions"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["result"]["protocolVersion"],
        "2025-11-25"
    );
    let (status, _, text) = http_post(
        &router,
        &[JSON, ACCEPT],
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
    )
    .await;
    assert_eq!((status, text.as_str()), (StatusCode::ACCEPTED, ""));
    let (status, _, text) = http_post(
        &router,
        &[JSON, ACCEPT, ("mcp-protocol-version", "2025-11-25")],
        legacy(2, "tools/list", json!({})).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(serde_json::from_str::<Value>(&text).unwrap()["result"]["tools"].is_array());
    let (status, _, text) = http_post(&router, &[JSON, ACCEPT], "{not json".to_string()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["error"]["code"],
        -32700
    );

    for method in ["GET", "DELETE"] {
        let request = Request::builder()
            .method(method)
            .uri("/mcp")
            .header(header::HOST, "localhost")
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()[header::ALLOW], "POST");
    }
}

#[tokio::test]
async fn http_refuses_foreign_origins_hosts_and_missing_tokens() {
    let (server, _workspace) = server();
    let router = http_router(server);
    let ping = legacy(1, "ping", json!({})).to_string();
    let (status, _, _) = http_post(
        &router,
        &[JSON, ("origin", "https://evil.example")],
        ping.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = http_post(
        &router,
        &[JSON, ("origin", "http://localhost:5173")],
        ping.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // DNS rebinding: the Host header names another machine.
    let request = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::HOST, "attacker.example:8080")
        .header("content-type", "application/json")
        .body(Body::from(ping.clone()))
        .unwrap();
    assert_eq!(
        router.clone().oneshot(request).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    let config = McpConfig {
        bearer_token: Some("s3cret".to_string()),
        allowed_origins: vec!["https://console.example.org".to_string()],
        ..McpConfig::default()
    };
    let (server, _workspace2) = server_with(config, false);
    let router = http_router(server);
    let (status, headers, _) = http_post(&router, &[JSON], ping.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(headers.get(header::WWW_AUTHENTICATE).is_some());
    let (status, _, _) = http_post(
        &router,
        &[JSON, ("authorization", "Bearer wrong")],
        ping.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = http_post(
        &router,
        &[
            JSON,
            ("authorization", "Bearer s3cret"),
            ("origin", "https://console.example.org"),
        ],
        ping.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = http_post(
        &router,
        &[
            JSON,
            ("authorization", "Bearer s3cret"),
            ("origin", "https://evil.example"),
        ],
        ping,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn http_streams_progress_as_server_sent_events() {
    let (server, _workspace) = server();
    let router = http_router(server);
    // wait_seconds 0 on a running job: one poll, then the result.
    let mut request = modern(
        5,
        "tools/call",
        json!({"name": "job_status", "arguments": {"job_id": "j1", "wait_seconds": 1}}),
    );
    request["params"]["_meta"]["progressToken"] = json!("p5");
    let (status, headers, text) = http_post(
        &router,
        &[
            JSON,
            ACCEPT,
            VERSION,
            ("mcp-method", "tools/call"),
            ("mcp-name", "job_status"),
        ],
        request.to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    assert_eq!(headers["x-accel-buffering"], "no");
    let events = text
        .split("\n\n")
        .filter_map(|block| block.lines().find_map(|line| line.strip_prefix("data:")))
        .map(|data| serde_json::from_str::<Value>(data.trim()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(events.first().unwrap()["method"], "notifications/progress");
    let last = events.last().unwrap();
    assert_eq!(last["id"], 5);
    assert_eq!(last["result"]["structuredContent"]["state"], "running");
    assert!(
        last["result"]["structuredContent"]["hint"]
            .as_str()
            .unwrap()
            .contains("job_status")
    );
}
