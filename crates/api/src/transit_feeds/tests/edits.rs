//! Requests with timetable edits.

use super::*;

const ROUTE: &str = "/v1/transit-route";

fn ride(answer: &Value) -> (i64, &str) {
    let legs = answer["result"]["legs"].as_array().unwrap();
    let ride = legs.iter().find(|leg| leg["leg_type"] == "transit");
    let ride = ride.unwrap_or_else(|| panic!("no ride in {answer}"));
    (
        ride["departure_s"].as_i64().unwrap(),
        ride["route_id"].as_str().unwrap(),
    )
}

#[tokio::test]
async fn a_request_names_or_carries_an_edit() {
    let api = Api::new();
    let path = "/v1/transit-edits/early";
    let document = json!({
        "label": "Earlier",
        "base": {"feed_ids": ["east"]},
        "changes": [{"id": "early", "op": "shift_trips", "select": {"route_ids": ["r"]}, "by_s": -120}],
        "variants": [
            {"variant_id": "shift"},
            {"variant_id": "line", "without": ["early"], "changes": [{
                "op": "add_line", "line_id": "fast", "short_name": "F", "bidirectional": false,
                "stops": [{"stop_id": "A"}, {"name": "New", "lon": 6.05, "lat": 53.0}],
                "services": [{"departures": ["08:01"]}]
            }]}
        ],
        "default_variant": "shift"
    });
    let stored = api.ok("PUT", path, document.clone()).await;
    assert_eq!(stored["edit"]["version"], 1);
    assert_eq!(stored["base_recorded"], true);
    assert!(stored["edit"]["base"]["feeds"][0]["routes"]["r"].is_object());
    let again = api.ok("PUT", path, stored["edit"].clone()).await;
    assert_eq!(again["is_new_version"], false);
    let (status, _) = api
        .call(
            "PUT",
            &format!("{path}?expected_version=3"),
            document.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Without the edit: 08:05. The request with an edit names no feed.
    let plain = api
        .ok("POST", ROUTE, journey(6.02, json!({"feed_id": "east"})))
        .await;
    assert_eq!(ride(&plain).0, 8 * 3600 + 300);
    assert!(plain["service"].get("edits").is_none());
    let early = api
        .ok("POST", ROUTE, journey(6.02, json!({"edits": ["early"]})))
        .await;
    assert_eq!(ride(&early).0, 8 * 3600 + 180);
    assert_eq!(early["service"]["edits"]["applied"][0]["variant"], "shift");
    let line = api
        .ok(
            "POST",
            ROUTE,
            journey(6.05, json!({"edits": ["early:line"]})),
        )
        .await;
    assert_eq!(ride(&line), (8 * 3600 + 60, "fast"));
    let inline = json!({"feed_id": "east", "edits": [{"edit": document, "variant": "line"}]});
    let inline = api.ok("POST", ROUTE, journey(6.05, inline)).await;
    assert_eq!(inline["result"], line["result"]);

    let (status, _) = api
        .call("POST", ROUTE, journey(6.02, json!({"edits": ["other"]})))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = api
        .call("POST", ROUTE, journey(6.02, json!({"edits": ["early:x"]})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_edit_endpoints_answer_for_an_inline_document() {
    let api = Api::new();
    let edits = json!([{"edit": {
        "base": {"feed_ids": ["east"]},
        "changes": [{"op": "set_headway", "select": {"route_ids": ["r"]},
            "windows": [{"start": "08:00", "end": "09:00", "headway_min": 15}]}]
    }}]);
    let with = |more: Value| {
        let mut body = json!({"edits": edits});
        body.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        body
    };
    let apply = |what: &str| format!("/v1/transit-edits/apply/{what}");
    let check = api.ok("POST", &apply("check"), with(json!({}))).await;
    assert_eq!(check["changes"][0]["op"], "set_headway");
    let map = api.ok("POST", &apply("map"), with(json!({}))).await;
    assert_eq!(map["map"]["features"][0]["properties"]["runs_after"], 5);
    let fleet = api
        .ok("POST", &apply("fleet"), with(json!({"layover_s": 60})))
        .await;
    assert_eq!(fleet["after"]["trip_count"], 5);

    for content in ["full", "changes"] {
        let request = Request::builder()
            .method("POST")
            .uri(apply("export"))
            .header("content-type", "application/json")
            .body(Body::from(with(json!({"content": content})).to_string()))
            .unwrap();
        let response = api.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(bytes.starts_with(b"PK"));
    }

    // The built feed gives what the request with the edit gives.
    let build = with(json!({"output_feed_id": "east_often"}));
    let job = api.ok("POST", &apply("build"), build).await;
    let job = format!("/v1/workspace/jobs/{}", job["job_id"].as_str().unwrap());
    let done = loop {
        let state = api.ok("GET", &job, Value::Null).await;
        if state["state"] != "running" {
            break state;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(done["state"], "done", "{done}");
    let mut ask = journey(6.02, json!({"feed_id": "east_often"}));
    ask["request"]["time"]["datetime"] = json!("2026-12-14T08:20:00");
    let built = api.ok("POST", ROUTE, ask.clone()).await;
    ask.as_object_mut().unwrap().remove("feed_id");
    ask["edits"] = edits.clone();
    let edited = api.ok("POST", ROUTE, ask).await;
    assert_eq!(ride(&built), ride(&edited));

    let compare =
        json!({"base_feed_id": "east", "changed_feed_id": "east_often", "edit_id": "back"});
    let compare = api
        .ok("POST", "/v1/transit-edits/convert/compare", compare)
        .await;
    assert_eq!(compare["edit"]["edit_id"], "back");
    assert_eq!(compare["summary"]["added_runs"], 5);
}

#[tokio::test]
async fn the_rail_tracks_read_an_upload_when_one_is_named() {
    let api = Api::new();
    let path = "/v1/workspace/rail-tracks";
    for source in ["missing.osm.pbf", "../dataset.osm.pbf", ""] {
        let (status, answer) = api.call("POST", path, json!({"source": source})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{source}: {answer}");
    }
    let (status, _) = api.call("POST", path, json!({"other": 1})).await;
    assert!(status.is_client_error());
}
