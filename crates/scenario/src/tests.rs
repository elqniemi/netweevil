use netweevil_query::testing::{edge, topology};
use serde_json::{Value, json};

use crate::base::{Base, CheckStatus, check, stamp};
use crate::bundle::{closure, export, import};
use crate::store::{SaveOptions, delete, save};
use crate::*;

fn put(store: &MemoryStore, kind: DocumentKind, document: Value) -> Value {
    save(store, kind, &document, &SaveOptions::default()).expect("the document saves")
}

/// A part with a parameter, a scenario that uses it, and a plan with a sweep.
fn library() -> MemoryStore {
    let store = MemoryStore::default();
    put(
        &store,
        DocumentKind::Part,
        json!({"id": "zone", "parameters": {"limit": {"default": 30}}, "changes": [
            {"id": "speed", "kind": "set_edges", "where": {"features": [1]},
             "set": {"max_speed_kph": "${limit}"}}
        ]}),
    );
    put(
        &store,
        DocumentKind::Scenario,
        json!({"id": "calm", "parts": ["zone@1"], "changes": [
            {"id": "shut", "kind": "close", "where": {"features": [2]}}
        ]}),
    );
    put(
        &store,
        DocumentKind::Plan,
        json!({"id": "limits", "scenarios": ["calm"], "sweeps": [
            {"id": "by-limit", "scenario": "calm", "parameters": {"limit": [20, 50]}}
        ]}),
    );
    store
}

#[test]
fn a_plan_resolves_parts_parameters_and_sweeps() {
    let plan = resolve_plan(&library(), &json!("limits")).unwrap();
    assert!(plan.baseline.changes.is_empty());
    let limits = plan.scenarios.iter().map(|scenario| {
        assert_eq!(scenario.changes.len(), 2, "the part and the own change");
        match &scenario.changes[0].change.kind {
            ChangeKind::SetEdges(change) => change.set.max_speed_kph.unwrap(),
            other => panic!("{other:?}"),
        }
    });
    assert_eq!(limits.collect::<Vec<_>>(), [30.0, 20.0, 50.0]);

    let wrong = json!({"scenario": "calm", "parameters": {"limt": 5}});
    assert!(resolve_scenario(&library(), &wrong).is_err(), "a typo");
}

#[test]
fn lelylijn_example_resolves_both_sweeps() {
    let store = MemoryStore::default();
    let bridge = parse_text(include_str!(
        "../../../examples/scenarios/herebrug_closed.yml"
    ))
    .unwrap();
    put(&store, DocumentKind::Scenario, bridge);
    let example = parse_text(include_str!(
        "../../../examples/scenarios/lelylijn_plan.json"
    ))
    .unwrap();
    let plan = resolve_plan(&store, &example).unwrap();
    assert_eq!(plan.scenarios.len(), 6);
}

#[test]
fn versions_guard_edits_and_references_guard_deletes() {
    let store = library();
    let edit = json!({"id": "zone", "changes": []});
    let options = |expected_version| SaveOptions {
        expected_version: Some(expected_version),
        ..Default::default()
    };
    let saved = save(&store, DocumentKind::Part, &edit, &options(1)).unwrap();
    assert_eq!(saved["version"], 2);
    let late = save(&store, DocumentKind::Part, &edit, &options(1));
    assert!(matches!(late, Err(ScenarioError::Conflict(_))), "{late:?}");
    // The scenario names version 1 and keeps its meaning.
    let calm = resolve_scenario(&store, &json!("calm")).unwrap();
    assert_eq!(calm.changes.len(), 2);

    let used = delete(&store, DocumentKind::Part, "zone", false);
    assert!(matches!(used, Err(ScenarioError::Conflict(_))), "{used:?}");
}

#[test]
fn an_exported_plan_means_the_same_in_another_store() {
    let store = library();
    let reference = Reference::parse("limits").unwrap();
    let bundle = export(&store, DocumentKind::Plan, &reference).unwrap();
    assert_eq!(bundle.documents.len(), 3);

    // The other store has another part with this id already.
    let other = MemoryStore::default();
    let zone = json!({"id": "zone", "changes": []});
    put(&other, DocumentKind::Part, zone);
    import(&other, &bundle, None).unwrap();
    let again = import(&other, &bundle, None).unwrap();
    assert!(again.iter().all(|document| document.state == "kept"));
    let meaning = |store| {
        let plan = resolve_plan(store, &json!("limits")).unwrap();
        let changes = |scenario: ResolvedScenario| {
            let changes = scenario.changes.into_iter();
            changes.map(|change| change.change).collect::<Vec<_>>()
        };
        plan.scenarios.into_iter().map(changes).collect::<Vec<_>>()
    };
    assert_eq!(meaning(&store), meaning(&other));
}

/// An update of the dataset renumbers the edges and splits one of them.
#[test]
fn edge_ids_follow_an_update_of_the_dataset() {
    let nodes = [(6.50, 53.2), (6.51, 53.2), (6.52, 53.2)];
    let before = topology(&nodes, &[edge(0, 0, 1, 7, 668), edge(1, 1, 2, 8, 668)]);
    let nodes = [(6.50, 53.2), (6.505, 53.2), (6.51, 53.2), (6.52, 53.2)];
    let after = topology(
        &nodes,
        &[
            edge(0, 2, 3, 8, 668),
            edge(1, 0, 1, 7, 334),
            edge(2, 1, 2, 7, 334),
        ],
    );
    let base = |topology, topology_id| Base {
        dataset_id: "d",
        topology_id,
        topology,
        names: None,
        unknown_elements: None,
        transit: None,
    };
    let store = MemoryStore::default();
    let mut scenario = json!({"schema": SCENARIO_SCHEMA, "id": "s", "changes": [
        {"id": "a", "kind": "close", "where": {"edges": [0]}},
        {"id": "b", "kind": "close", "where": {"edges": [1]}},
        {"id": "c", "kind": "close", "where": {"features": [99]}},
        {"id": "d", "kind": "signals", "where": {"nodes": [1, "x"]}, "control": "signals"}
    ]});
    stamp(&mut scenario, base(&before, "one")).unwrap();
    let documents = closure(&store, DocumentKind::Scenario, scenario).unwrap();

    let same = check(&documents[..], base(&before, "one"), false).unwrap();
    let states = |report: &base::CheckReport| {
        let changes = &report.documents[0].changes;
        changes
            .iter()
            .map(|change| change.status)
            .collect::<Vec<_>>()
    };
    use CheckStatus::{Broken, Moved, Ok};
    assert_eq!(states(&same), [Ok, Ok, Broken, Ok]);
    let moved = check(&documents[..], base(&after, "two"), true).unwrap();
    assert_eq!(states(&moved), [Moved, Moved, Broken, Moved]);
    let migrated = &moved.migrated[0];
    assert_eq!(migrated["changes"][0]["where"]["edges"], json!([1, 2]));
    assert_eq!(migrated["changes"][1]["where"]["edges"], json!([0]));
    assert_eq!(
        migrated["changes"][3]["where"]["nodes"],
        json!([2, "x"]),
        "a junction follows by its place"
    );
    assert_eq!(migrated["base"]["topology"], "two");

    // An edit log follows as a whole: never when one of its edges is gone,
    // and also when it names no ids.
    let log = |operation: Value| {
        let mut log = json!({"schema": EDITS_SCHEMA, "id": "l", "operations": [operation]});
        stamp(&mut log, base(&before, "one")).unwrap();
        let documents = closure(&store, DocumentKind::Edits, log).unwrap();
        check(&documents, base(&after, "two"), true)
            .unwrap()
            .migrated
    };
    let moved = log(json!({"op": "delete_edge", "edge": {"edge": 1}}));
    assert_eq!(moved[0]["operations"][0]["edge"]["edge"], 0);
    assert!(log(json!({"op": "delete_edge", "edge": {"edge": 0}})).is_empty());
    let free = log(json!({"op": "add_node", "at": [6.5, 53.2]}));
    assert_eq!(free[0]["base"]["topology"], "two");
}

/// Each kind has its own check, and a pinned reference follows the migrated
/// version of a part.
#[test]
fn an_update_checks_every_kind_and_moves_references() {
    let nodes = [(6.50, 53.2), (6.51, 53.2), (6.52, 53.2)];
    let before = topology(&nodes, &[edge(0, 0, 1, 7, 668), edge(1, 1, 2, 8, 668)]);
    let after = topology(&nodes, &[edge(0, 1, 2, 8, 668), edge(1, 0, 1, 7, 668)]);
    let unknown = |site: &str, operations: &[IndoorOperation]| match site {
        "hall" => Ok(operations[0].elements.clone()),
        _ => Err(ScenarioError::invalid("no such site")),
    };
    let base = |topology, topology_id| Base {
        dataset_id: "d",
        topology_id,
        topology,
        names: None,
        unknown_elements: Some(&unknown),
        transit: None,
    };
    let store = MemoryStore::default();
    let mut part = json!({"schema": PART_SCHEMA, "id": "p", "changes": [
        {"id": "slow", "kind": "traffic", "where": {"edges": [0]}, "factor": 0.5},
        {"id": "peak", "kind": "traffic", "factor": 0.8},
        {"id": "live", "kind": "traffic", "updates": [{"feature_id": 99, "closed": true}]},
        {"id": "people", "kind": "demand", "factor": 1.1},
        {"id": "lift", "kind": "indoor", "site_id": "hall", "operations": [{"elements": ["gone"]}]}
    ]});
    stamp(&mut part, base(&before, "one")).unwrap();
    put(&store, DocumentKind::Part, part);
    put(
        &store,
        DocumentKind::Scenario,
        json!({"id": "s", "parts": ["p@1"]}),
    );
    put(
        &store,
        DocumentKind::Plan,
        json!({"id": "plan", "scenarios": ["s", {"id": "inline", "changes": [
            {"kind": "close", "where": {"features": [99]}}]}]}),
    );

    let documents = base::stored_documents(&store).unwrap();
    let report = check(&documents, base(&after, "two"), true).unwrap();
    use CheckStatus::{Broken, Moved, Ok as Same};
    let states = report.documents.iter().map(|document| {
        let changes = document.changes.iter();
        changes.map(|change| change.status).collect::<Vec<_>>()
    });
    let states = states.collect::<Vec<_>>();
    assert_eq!(states[0], [Moved, Same, Broken, Same, Broken]);
    assert_eq!(states[2], [Broken], "a scenario inside the plan");

    let options = SaveOptions::default();
    let saved = base::save_migrated(&store, &documents, &report, &options).unwrap();
    assert_eq!(saved.len(), 2, "the part and the scenario that names it");
    let read = |kind, id: &str| store.find(kind, &Reference::parse(id).unwrap()).unwrap();
    let part = read(DocumentKind::Part, "p@2");
    assert_eq!(part["changes"][0]["where"]["edges"], json!([1]));
    assert_eq!(read(DocumentKind::Scenario, "s")["parts"], json!(["p@2"]));
}

/// The street side and the data side in one store: an edit log, a network
/// edit and a signal on renumbered edges and nodes, and changes of data that
/// name no ids.
#[test]
fn an_update_moves_edits_logs_and_signal_nodes() {
    let nodes = [(6.50, 53.2), (6.51, 53.2), (6.52, 53.2)];
    let before = topology(&nodes, &[edge(0, 0, 1, 7, 668), edge(1, 1, 2, 8, 668)]);
    // The same streets with other node and edge ids.
    let nodes = [(6.51, 53.2), (6.50, 53.2), (6.52, 53.2)];
    let after = topology(&nodes, &[edge(0, 0, 2, 8, 668), edge(1, 1, 0, 7, 668)]);
    let base = |topology, topology_id| Base {
        dataset_id: "d",
        topology_id,
        topology,
        names: None,
        unknown_elements: None,
        transit: None,
    };
    let store = MemoryStore::default();
    let mut log = json!({"schema": EDITS_SCHEMA, "id": "l", "operations": [
        {"op": "delete_edge", "edge": {"edge": 1}}
    ]});
    stamp(&mut log, base(&before, "one")).unwrap();
    put(&store, DocumentKind::Edits, log);
    let mut part = json!({"schema": PART_SCHEMA, "id": "p", "changes": [
        {"id": "road", "kind": "network_edit", "operations": [
            {"op": "delete_edge", "edge": 0},
            {"op": "add_edge", "points": [{"node": 1}, [6.515, 53.21]], "set": {"highway": "residential"}}
        ]},
        {"id": "lights", "kind": "signals", "where": {"nodes": [1]}, "control": "signals"},
        {"id": "shops", "kind": "places", "add": [{"id": "x", "lon": 6.5, "lat": 53.2}]},
        {"id": "run", "kind": "simulation", "demand_factor": 1.2}
    ]});
    stamp(&mut part, base(&before, "one")).unwrap();
    put(&store, DocumentKind::Part, part);
    put(
        &store,
        DocumentKind::Scenario,
        json!({"id": "s", "parts": ["p@1"]}),
    );

    let documents = base::stored_documents(&store).unwrap();
    let report = check(&documents, base(&after, "two"), true).unwrap();
    use CheckStatus::{Moved, Ok as Same};
    let states = |id: &str| {
        let document = report.documents.iter().find(|document| document.id == id);
        let changes = document.unwrap().changes.iter();
        changes.map(|change| change.status).collect::<Vec<_>>()
    };
    assert_eq!(states("p"), [Moved, Moved, Same, Same]);
    assert_eq!(states("l"), [Moved]);

    let saved = base::save_migrated(&store, &documents, &report, &SaveOptions::default()).unwrap();
    assert_eq!(
        saved.len(),
        3,
        "the log, the part and the scenario: {saved:?}"
    );
    let read = |kind, id: &str| store.find(kind, &Reference::parse(id).unwrap()).unwrap();
    let part = read(DocumentKind::Part, "p@2");
    let road = &part["changes"][0]["operations"];
    assert_eq!(road[0]["edge"], 1);
    assert_eq!(road[1]["points"][0]["node"], 0);
    assert_eq!(part["changes"][1]["where"]["nodes"], json!([0]));
    let log = read(DocumentKind::Edits, "l@2");
    assert_eq!(log["operations"][0]["edge"]["edge"], 0);
    assert_eq!(read(DocumentKind::Scenario, "s")["parts"], json!(["p@2"]));
}

/// A batch ignores traffic. The plan keeps that, so that it gives the same
/// times on a server with traffic data.
#[test]
fn a_batch_converts_to_requests_of_the_same_engine() {
    let point = |id: &str| json!({"id": id, "lon": 6.5, "lat": 53.2});
    let batch = json!({
        "batch_id": "b", "departure_time": "2026-05-05T08:00:00+02:00",
        "scenarios": [{"id": "closed", "overlay": {"id": "closed", "features": [
            {"source_feature_id": 7, "force_closed": true}]}}],
        "routes": [{"route_id": "r", "origin": point("a"), "destination": point("b")}],
        "matrices": [{"analysis_id": "m", "origins": {"points": [point("a")]},
                      "destinations": {"points": [point("b")]}}]
    });
    let plan = convert::batch_plan(&serde_json::from_value(batch).unwrap(), None).unwrap();
    let pointers = ["/request", "/request/origins"];
    for (analysis, pointer) in plan.analyses.iter().zip(pointers) {
        let timed = analysis.request.pointer(pointer).unwrap();
        assert_eq!(timed["departure_time"], "2026-05-05T08:00:00+02:00");
        assert_eq!(timed["traffic"], "off");
    }
    let plan = resolve_plan(&MemoryStore::default(), &plan.to_value()).unwrap();
    assert_eq!(plan.scenarios[0].changes.len(), 1);
}
