//! A scenario with network edits gives what a dataset gives that was built
//! with the same changes.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use netweevil_core::{AccessMask, EDGE_FLAG_TARGET_TRAFFIC_SIGNAL, SignalTiming, TopologyBundle};
use netweevil_ingest::network_edit::{SourceNetwork, read_osm_change, write_osm_change};
use netweevil_ingest::{
    DatasetImportOptions, DatasetUpdateInput, DatasetUpdateOptions, ReorderPolicy, import_dataset,
    update_dataset,
};
use netweevil_persist::manifest::DatasetManifest;
use netweevil_persist::{
    WorkspacePaths, read_acceleration_bundle, read_edge_name_bundle, read_topology_bundle,
    restore_dataset_state, write_dataset_manifest,
};
use netweevil_profile::{ProfileDocument, load_profile};
use netweevil_query::{PreparedRoutingEngine, RouteRequest};
use serde_json::{Value, json};

use super::dataset::{EditedDataset, apply_to_dataset};
use super::log::{Authorship, EditLog, Step};
use super::{diff, from_osm_changes, geojson};
use crate::{Engine, MemoryStore, StreetChanges, StreetContext, StreetState, resolve_scenario};

const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

struct Base {
    paths: WorkspacePaths,
    dir: PathBuf,
    manifest: DatasetManifest,
    profiles: Vec<ProfileDocument>,
    built: Built,
}

/// A dataset with the engine of each profile.
struct Built {
    topology: Arc<TopologyBundle>,
    names: Vec<String>,
    engines: Vec<PreparedRoutingEngine>,
}

impl Built {
    fn load(manifest: &DatasetManifest, profiles: &[ProfileDocument]) -> Self {
        let topology_ref = manifest.topology_bundle.as_ref().unwrap();
        let acceleration_ref = manifest.acceleration_bundle.as_ref().unwrap();
        let topology = Arc::new(read_topology_bundle(&topology_ref.path).unwrap());
        let acceleration = Arc::new(read_acceleration_bundle(&acceleration_ref.path).unwrap());
        let names = read_edge_name_bundle(&manifest.edge_name_bundle.as_ref().unwrap().path);
        let engine = |profile: &ProfileDocument| {
            let metrics = netweevil_profile::compile_profile_metrics_with_progress(
                profile,
                &topology,
                topology_ref.bundle_id.clone(),
                Some((&acceleration, acceleration_ref.bundle_id.clone())),
                |_| {},
            )
            .unwrap();
            let (topology, acceleration) = (Arc::clone(&topology), Arc::clone(&acceleration));
            PreparedRoutingEngine::new(topology, Arc::new(metrics), Some(acceleration)).unwrap()
        };
        Self {
            engines: profiles.iter().map(engine).collect(),
            names: names.unwrap().names.to_vec(),
            topology,
        }
    }
}

/// The committed extract of the centre of Groningen, imported once.
fn base() -> &'static Base {
    static BASE: OnceLock<Base> = OnceLock::new();
    BASE.get_or_init(|| {
        // The base lives as long as the process, so a run clears the folders
        // of runs that ended.
        let temp = std::env::temp_dir();
        for entry in std::fs::read_dir(&temp).into_iter().flatten().flatten() {
            let name = entry.file_name().into_string().unwrap_or_default();
            if let Some(pid) = name.strip_prefix("netweevil-edits-")
                && !Path::new("/proc").join(pid).exists()
            {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
        let dir = temp.join(format!("netweevil-edits-{}", std::process::id()));
        let paths = WorkspacePaths::discover(&dir).unwrap();
        let source = Path::new(REPOSITORY).join("web/public/sample/groningen-centre.osm.pbf");
        let options = DatasetImportOptions {
            name: "centre".into(),
            source: source.display().to_string(),
            ..Default::default()
        };
        let manifest = import_dataset(&paths, &[source], options, |_| {}).unwrap();
        let profiles = ["car_research_v1", "cycling_north_nl_2026_05"].map(|name| {
            load_profile(Path::new(REPOSITORY).join(format!("examples/profiles/{name}.yml")))
                .unwrap()
        });
        // An engine counts no turn between edges of one OSM way. Where an
        // attribute changes inside a way, OSM data needs two ways, and a
        // dataset made from it counts a turn that the scenario does not.
        let mut no_turns = profiles[0].clone();
        no_turns.turns.left_penalty_s = 0.0;
        no_turns.turns.right_penalty_s = 0.0;
        let [car, bicycle] = profiles;
        let profiles = [car, bicycle, no_turns];
        Base {
            built: Built::load(&manifest, &profiles),
            paths,
            dir,
            manifest,
            profiles: profiles.into(),
        }
    })
}

fn changes(changes: Value) -> StreetChanges {
    let scenario = json!({"changes": changes});
    let resolved = resolve_scenario(&MemoryStore::default(), &scenario).unwrap();
    StreetChanges::of(&resolved, &base().built.topology, &[Engine::Street]).unwrap()
}

fn evaluate(operations: &Value) -> crate::Result<StreetState> {
    let base = base();
    let context = StreetContext {
        names: Some(&base.built.names),
        heights: None,
    };
    let change = json!([{"id": "edit", "kind": "network_edit", "operations": operations}]);
    StreetState::prepare_with(&base.built.topology, &context, &changes(change))
}

fn engines(state: &StreetState) -> Vec<PreparedRoutingEngine> {
    let base = base();
    (base.built.engines.iter().zip(&base.profiles))
        .map(|(engine, profile)| engine.with_network_patch(profile, &state.patch).unwrap())
        .collect()
}

/// Routes between the points of a grid over the extract. `via` are places
/// that the edits touch.
fn routes(engine: &PreparedRoutingEngine, via: &[[f64; 2]]) -> Vec<Option<(f64, f64)>> {
    let nodes = &base().built.topology.nodes;
    let range = |values: Vec<f64>| {
        let low = values.iter().copied().fold(f64::MAX, f64::min);
        (low, values.iter().copied().fold(f64::MIN, f64::max))
    };
    let (west, east) = range(nodes.iter().map(|node| node.lon()).collect());
    let (south, north) = range(nodes.iter().map(|node| node.lat()).collect());
    let mut points = via.to_vec();
    for x in 1..6 {
        for y in 1..6 {
            let (x, y) = (f64::from(x) / 6.0, f64::from(y) / 6.0);
            points.push([west + (east - west) * x, south + (north - south) * y]);
        }
    }
    let mut result = Vec::new();
    for (i, from) in points.iter().enumerate() {
        for (j, to) in points.iter().enumerate().filter(|&(j, _)| i != j) {
            let request: RouteRequest = serde_json::from_value(json!({
                "route_id": format!("{i}-{j}"),
                "origin": {"id": "o", "lon": from[0], "lat": from[1]},
                "destination": {"id": "d", "lon": to[0], "lat": to[1]},
            }))
            .unwrap();
            let route = engine.execute_route(&request).ok();
            result.push(route.map(|route| {
                (
                    route.summary.total_generalized_cost,
                    route.summary.total_distance_m as f64,
                )
            }));
        }
    }
    result
}

/// Exports the edits, updates a copy of the dataset with them, and compares
/// every route of `profiles`. Returns how many routes the edits changed.
fn assert_same_as_rebuilt(
    case: &str,
    operations: Value,
    via: &[[f64; 2]],
    profiles: Range<usize>,
) -> usize {
    let base = base();
    let state = evaluate(&operations).unwrap_or_else(|error| panic!("{case}: {error}"));
    let source = SourceNetwork::open(&base.manifest, &base.built.topology).unwrap();
    let export = state.to_osm_changes(&source).unwrap();
    assert!(export.not_exported.is_empty(), "{:?}", export.not_exported);
    let file = base.dir.join(format!("{case}.osc"));
    let text = write_osm_change(&export.objects);
    std::fs::write(&file, &text).unwrap();

    // The file read back gives the same network.
    let objects = read_osm_change(&text).unwrap();
    let import = from_osm_changes(&source, &base.built.topology, &objects, "").unwrap();
    assert!(import.not_imported.is_empty(), "{:?}", import.not_imported);
    let again = evaluate(&import.operations.clone().into())
        .unwrap_or_else(|error| panic!("{case}: {error}\n{:#?}", import.operations));
    let same = |a: &StreetState, b: &StreetState| {
        let pairs = engines(a).into_iter().zip(engines(b));
        for (a, b) in pairs.skip(profiles.start).take(profiles.len()) {
            let close = |a: &Option<(f64, f64)>, b: &Option<(f64, f64)>| match (a, b) {
                (Some(a), Some(b)) => (a.0 - b.0).abs() < 0.05,
                (a, b) => a == b,
            };
            let (a, b) = (routes(&a, via), routes(&b, via));
            let differs = a.iter().zip(&b).position(|(a, b)| !close(a, b));
            if let Some(index) = differs {
                panic!(
                    "{case}, route {index}: {:?} and {:?} with {:#?}",
                    a[index], b[index], import.operations
                );
            }
        }
    };
    same(&state, &again);
    // So do the operations as GeoJSON.
    let features = geojson::to_geojson(&state, operations.as_array().unwrap());
    assert_eq!(json!(geojson::from_geojson(&features).unwrap()), operations);

    let mut manifest = base.manifest.clone();
    manifest.dataset_id.0 = case.into();
    write_dataset_manifest(&base.paths, &manifest).unwrap();
    let options = DatasetUpdateOptions {
        dataset_id: case.into(),
        input: DatasetUpdateInput::OsmChanges(vec![file]),
        reorder: ReorderPolicy::Never,
    };
    let report = update_dataset(&base.paths, options, |_| {}).unwrap();
    let rebuilt = Built::load(&report.manifest, &base.profiles);

    let mut changed = 0;
    for ((planned, rebuilt), before) in engines(&state)
        .iter()
        .zip(&rebuilt.engines)
        .zip(&base.built.engines)
        .skip(profiles.start)
        .take(profiles.len())
    {
        let (planned, rebuilt) = (routes(planned, via), routes(rebuilt, via));
        for (index, (a, b)) in planned.iter().zip(&rebuilt).enumerate() {
            let same = match (a, b) {
                (Some(a), Some(b)) => (a.0 - b.0).abs() < 0.05 && (a.1 - b.1).abs() < 0.5,
                (None, None) => true,
                _ => false,
            };
            assert!(same, "{case}, route {index}: planner {a:?}, rebuilt {b:?}");
        }
        assert!(planned.iter().flatten().count() > planned.len() / 2);
        let before = routes(before, via);
        changed += planned.iter().zip(&before).filter(|(a, b)| a != b).count();
    }
    changed
}

/// A two-way residential street of the extract, longer than `length_m`.
fn street(length_m: f64) -> u32 {
    let topology = &base().built.topology;
    let mut edges = 0..topology.edge_count() as u32;
    let found = edges.find(|&edge| {
        let profile = topology.edge_profile(edge as usize);
        let car = |edge: u32| {
            let mask = topology.edge_profile(edge as usize).access_mask.0;
            mask & AccessMask::CAR != 0
        };
        let routing = topology.routing_edge(edge as usize);
        f64::from(routing.length_m) > length_m
            && profile.highway == netweevil_core::HighwayClass::Residential
            && car(edge)
            && topology.opposite_edge(edge).is_some_and(car)
    });
    found.expect("the extract has such a street")
}

fn position(node: u32) -> [f64; 2] {
    let node = &base().built.topology.nodes[node as usize];
    [node.lon(), node.lat()]
}

#[test]
fn an_added_street_gives_the_routes_of_a_rebuilt_dataset() {
    let topology = &base().built.topology;
    let (a, b) = (street(60.0), street(90.0));
    let from = topology.routing_edge(a as usize).from.0;
    let to = topology.routing_edge(b as usize).to.0;
    let (start, end) = (position(from), position(to));
    let middle = [(start[0] + end[0]) / 2.0 + 1e-4, (start[1] + end[1]) / 2.0];
    let operations = json!([{
        "id": "bridge", "op": "add_edge", "name": "Nieuwe brug", "structure": "bridge",
        "points": [{"node": from}, middle, {"node": to}],
        "set": {"highway": "secondary", "max_speed_kph": 70, "surface": "asphalt"}
    }]);
    let changed = assert_same_as_rebuilt("added", operations, &[start, middle, end], 0..2);
    assert!(changed > 0, "routes use the new street");
}

#[test]
fn a_removed_street_gives_the_routes_of_a_rebuilt_dataset() {
    let edge = street(60.0);
    let routing = base().built.topology.routing_edge(edge as usize);
    let via = [position(routing.from.0), position(routing.to.0)];
    let operations = json!([{"op": "delete_edge", "edge": edge}]);
    assert!(assert_same_as_rebuilt("removed", operations, &via, 0..2) > 0);
}

#[test]
fn a_split_street_gives_the_routes_of_a_rebuilt_dataset() {
    let topology = &base().built.topology;
    let (a, b) = (street(90.0), street(60.0));
    let to = topology.routing_edge(b as usize).from.0;
    let routing = topology.routing_edge(a as usize);
    let via = [
        position(routing.from.0),
        position(routing.to.0),
        position(to),
    ];
    let operations = json!([
        {"id": "cut", "op": "split_edge", "edge": a, "share": 0.4},
        {"op": "set_edge", "edge": {"ref": "cut/1"}, "set": {"max_speed_kph": 15}},
        {"id": "path", "op": "add_edge", "points": [{"ref": "cut"}, {"node": to}],
         "tags": {"highway": "cycleway", "oneway": "yes"}},
        {"op": "turn", "action": "ban", "modes": ["car"], "via": {"ref": "cut"},
         "from": {"ref": "cut", "lon": via[0][0], "lat": via[0][1]},
         "to": {"ref": "cut", "lon": via[1][0], "lat": via[1][1]}}
    ]);
    assert!(assert_same_as_rebuilt("split", operations, &via, 2..3) > 0);
}

#[test]
fn a_moved_node_gives_the_routes_of_a_rebuilt_dataset() {
    let node = base()
        .built
        .topology
        .routing_edge(street(60.0) as usize)
        .from
        .0;
    let [lon, lat] = position(node);
    let to = [lon + 3e-4, lat + 2e-4];
    let operations = json!([{"op": "move_node", "node": {"node": node}, "to": to}]);
    assert!(assert_same_as_rebuilt("moved", operations, &[[lon, lat], to], 0..2) > 0);
}

#[test]
fn mistakes_name_the_operation() {
    let edge = street(60.0);
    for (operation, part) in [
        (
            json!({"op": "add_edge", "points": [[6.56, 53.21], [6.57, 53.21]],
                "set": {"highway": "residential"}, "colour": "red"}),
            "colour",
        ),
        (
            json!({"op": "delete_edge", "edge": 4_000_000_000_u32}),
            "4000000000",
        ),
        (
            json!({"op": "split_edge", "edge": edge, "share": 1.5}),
            "share",
        ),
    ] {
        let operations = json!([{"op": "split_edge", "edge": edge, "share": 0.5}, operation]);
        match evaluate(&operations).map(|_| ()) {
            Err(crate::ScenarioError::Operation {
                operation: 2,
                message,
                change,
                ..
            }) => {
                assert_eq!(change, "scenario/edit");
                assert!(message.contains(part), "{message}");
            }
            other => panic!("{operations}: {other:?}"),
        }
    }
}

#[test]
fn undo_redo_and_named_states_give_identical_results() {
    let store = MemoryStore::default();
    let log = EditLog {
        store: &store,
        id: "work",
    };
    let append = |step: Step, expected: Option<u32>| {
        let by = Authorship::default();
        log.append(&step, expected, &by, None, |_, state| {
            evaluate(&state.operations.clone().into())
        })
    };
    let scenario = |edit: Value| {
        let change = json!({"kind": "network_edit", "id": "log"});
        let mut change = change.as_object().unwrap().clone();
        change.extend(edit.as_object().unwrap().clone());
        let resolved = resolve_scenario(&store, &json!({"changes": [change]})).unwrap();
        StreetChanges::of(&resolved, &base().built.topology, &[Engine::Street]).unwrap()
    };
    let answer = |changes: &StreetChanges| {
        let state = StreetState::prepare(&base().built.topology, None, changes).unwrap();
        let points = [position(10), position(4000)];
        let request: RouteRequest = serde_json::from_value(json!({
            "route_id": "r",
            "origin": {"id": "o", "lon": points[0][0], "lat": points[0][1]},
            "destination": {"id": "d", "lon": points[1][0], "lat": points[1][1]},
        }))
        .unwrap();
        let route = engines(&state)[0].execute_route(&request).unwrap();
        serde_json::to_string(&route).unwrap()
    };
    let (a, b) = (street(60.0), street(90.0));
    let node = base().built.topology.routing_edge(b as usize).from.0;

    append(
        Step::Edit(vec![json!({"op": "split_edge", "edge": a, "share": 0.5})]),
        Some(0),
    )
    .unwrap();
    let one = scenario(json!({"edits": "work"}));
    let name = |name: &str| Step::Name {
        name: name.into(),
        state: None,
    };
    append(name("first"), None).unwrap();
    let add = json!({
        "op": "add_edge", "points": [{"ref": "e1-1"}, {"node": node}],
        "tags": {"highway": "residential"}
    });
    let stale = append(Step::Edit(vec![add.clone()]), Some(1)).map(|_| ());
    assert!(matches!(stale, Err(crate::ScenarioError::Conflict(_))));
    append(Step::Edit(vec![add]), Some(2)).unwrap();
    let two = scenario(json!({"edits": "work"}));
    assert_ne!(one.key, two.key);

    append(Step::Undo, None).unwrap();
    let undone = scenario(json!({"edits": "work"}));
    assert_eq!(undone.key, one.key, "one engine serves both");
    assert_eq!(answer(&undone), answer(&one));
    append(Step::Redo, None).unwrap();
    assert_eq!(scenario(json!({"edits": "work"})).key, two.key);
    assert_eq!(
        scenario(json!({"edits": "work", "state": "first"})).key,
        one.key
    );
    assert_eq!(scenario(json!({"edits": "work@3"})).key, two.key);

    let states = [&one, &two]
        .map(|changes| StreetState::prepare(&base().built.topology, None, changes).unwrap());
    let found = diff::difference(&states[0], &states[1], &base().built.names, 100);
    assert_eq!(
        (found.edges.added, found.edges.removed, found.edges.changed),
        (2, 0, 0)
    );

    append(Step::Undo, None).unwrap();
    append(Step::Undo, None).unwrap();
    assert!(scenario(json!({"edits": "work"})).is_empty(), "the base");
    let nothing = append(Step::Undo, None).map(|_| ());
    assert!(matches!(nothing, Err(crate::ScenarioError::Conflict(_))));
    let history = log.history().unwrap();
    assert_eq!(history.entries.len(), 7);
    assert!(history.can_redo && !history.can_undo);
}

fn prepare(list: Value) -> crate::Result<StreetState> {
    let base = base();
    let context = StreetContext {
        names: Some(&base.built.names),
        heights: None,
    };
    StreetState::prepare_with(&base.built.topology, &context, &changes(list))
}

fn edit(operations: Value) -> Value {
    json!({"kind": "network_edit", "operations": operations})
}

/// The control of each edge that enters a node.
fn approaches(state: &StreetState, node: u32) -> Vec<(u32, Option<SignalTiming>)> {
    let topology = state.topology();
    let table = topology.edge_layers.junctions.as_deref();
    let into = topology.edges_into(node).iter();
    into.filter(|&&edge| !topology.edge_is_deleted(edge as usize))
        .map(|&edge| {
            let approach = table.and_then(|table| table.get(edge));
            (edge, approach.and_then(|approach| approach.timing.clone()))
        })
        .collect()
}

fn signal_flags(topology: &TopologyBundle) -> BTreeSet<[i64; 2]> {
    (0..topology.edge_count())
        .map(|edge| topology.routing_edge(edge))
        .filter(|edge| edge.flags & EDGE_FLAG_TARGET_TRAFFIC_SIGNAL != 0)
        .map(|edge| {
            let node = &topology.nodes[edge.to.0 as usize];
            [node.lon(), node.lat()].map(|degrees| (degrees * 1e6).round() as i64)
        })
        .collect()
}

/// A street of the extract that ends at a signal where another one arrives.
fn signal_street() -> u32 {
    let topology = &base().built.topology;
    let signal = |edge: u32| {
        topology.routing_edge(edge as usize).flags & EDGE_FLAG_TARGET_TRAFFIC_SIGNAL != 0
    };
    let car = |edge: u32| topology.edge_profile(edge as usize).access_mask.0 & AccessMask::CAR != 0;
    (0..topology.edge_count() as u32)
        .find(|&edge| {
            let routing = topology.routing_edge(edge as usize);
            let open = |edge: &&u32| car(**edge);
            routing.length_m > 40
                && signal(edge)
                && car(edge)
                && topology
                    .edges_into(routing.to.0)
                    .iter()
                    .filter(open)
                    .count()
                    >= 2
        })
        .expect("the extract has signals")
}

#[test]
fn signals_stand_at_new_junctions() {
    let topology = &base().built.topology;
    let (a, b) = (street(90.0), street(60.0));
    let to = topology.routing_edge(b as usize).from.0;
    let ends = topology.routing_edge(a as usize);
    let via = [position(ends.from.0), position(ends.to.0), position(to)];
    let operations = json!([
        {"id": "cut", "op": "split_edge", "edge": a, "share": 0.4},
        {"id": "link", "op": "add_edge", "points": [{"ref": "cut"}, {"node": to}],
         "set": {"highway": "residential"}},
        {"op": "set_node", "node": {"ref": "cut"}, "traffic_signal": true},
    ]);
    assert!(assert_same_as_rebuilt("signal", operations.clone(), &via, 2..3) > 0);
    let expected = prepare(json!([edit(operations.clone())])).unwrap();

    // The same junction with the lights from a `signals` change.
    let without = edit(json!(&operations.as_array().unwrap()[..2]));
    let node = topology.nodes.len() as u32;
    let at = &expected.topology().nodes[node as usize];
    let near = json!({"near": {"lon": at.lon(), "lat": at.lat(), "radius_m": 5}});
    let refs = json!({"refs": ["cut", "link"], "near": near["near"]});
    for place in [json!({"nodes": ["cut"]}), near, refs] {
        let signals = json!({"kind": "signals", "where": place, "control": "signals"});
        let state = prepare(json!([without, signals])).unwrap();
        assert_eq!(
            signal_flags(state.topology()),
            signal_flags(expected.topology())
        );
        let (found, wanted) = (engines(&state), engines(&expected));
        assert_eq!(routes(&found[0], &via), routes(&wanted[0], &via));
        assert_eq!(approaches(&state, node).len(), 3);

        // Phases by the new edges.
        let phases = json!([{"green_s": 50, "approaches": {"refs": ["link"]}}, {"green_s": 20}]);
        let mut plan = signals.clone();
        plan["plan"] = json!({"phases": phases});
        let state = prepare(json!([without, plan])).unwrap();
        let mut greens = approaches(&state, node)
            .into_iter()
            .map(|(_, timing)| timing.unwrap().green)
            .collect::<Vec<_>>();
        greens.sort_by(|a, b| a[0].0.total_cmp(&b[0].0));
        assert_eq!(
            greens,
            [vec![(0.0, 50.0)], vec![(50.0, 70.0)], vec![(50.0, 70.0)]]
        );
    }

    let signals =
        |node: Value| json!({"kind": "signals", "where": {"nodes": [node]}, "control": "signals"});
    let early = prepare(json!([signals("cut".into()), without])).map(|_| ());
    assert!(early.unwrap_err().to_string().contains("later change"));
    let number = prepare(json!([without, signals(node.into())])).map(|_| ());
    assert!(
        number
            .unwrap_err()
            .to_string()
            .contains("id of its operation")
    );
}

/// The control of a junction stays with its approaches when a later edit
/// splits one, removes one and adds one.
#[test]
fn control_follows_the_approaches_that_an_edit_changes() {
    let topology = &base().built.topology;
    let arrives = signal_street();
    let node = topology.routing_edge(arrives as usize).to.0;
    let car = |edge: u32| topology.edge_profile(edge as usize).access_mask.0 & AccessMask::CAR != 0;
    let removed = topology.edges_into(node).iter().copied();
    let removed = removed
        .filter(|&edge| edge != arrives && car(edge))
        .next_back()
        .unwrap();
    let far = topology.routing_edge(street(60.0) as usize).from.0;
    let edits = edit(json!([
        {"op": "split_edge", "edge": arrives, "share": 0.5},
        {"op": "delete_edge", "edge": removed},
        {"op": "add_edge", "points": [{"node": far}, {"node": node}], "structure": "bridge",
         "set": {"highway": "residential"}},
    ]));
    let signals = |members: Value| {
        let mut change = json!({"kind": "signals", "where": {"nodes": [node]}});
        change
            .as_object_mut()
            .unwrap()
            .extend(members.as_object().unwrap().clone());
        change
    };
    let plan = signals(json!({"control": "signals", "plan": {"cycle_s": 100, "green_share": 0.3}}));
    let after = prepare(json!([edits, plan])).unwrap();
    let before = prepare(json!([plan, edits])).unwrap();
    let table = |state: &StreetState| state.topology().edge_layers.junctions.clone().unwrap();
    assert_eq!(table(&before), table(&after), "either order");
    let found = approaches(&before, node);
    assert_eq!(table(&before).iter().count(), found.len());
    assert!(
        found
            .iter()
            .all(|(_, timing)| timing.as_ref().unwrap().cycle_s == 100.0)
    );
    assert!(
        found
            .iter()
            .any(|(edge, _)| *edge >= topology.edge_count() as u32)
    );
    for edge in [arrives, removed] {
        assert!(table(&before).get(edge).is_none(), "a removed approach");
    }
    let engines = [&before, &after].map(|state| engines(state).swap_remove(0));
    let via = [position(far), position(node)];
    assert_eq!(routes(&engines[0], &via), routes(&engines[1], &via));

    // Signals that are taken away do not come back with a new street, and
    // an edit of the node itself has the last word.
    let gone = prepare(json!([signals(json!({"remove": true})), edits])).unwrap();
    let place = position(node).map(|degrees| (degrees * 1e6).round() as i64);
    assert!(!signal_flags(gone.topology()).contains(&place));
    let off = edit(json!([{"op": "set_node", "node": {"node": node}, "traffic_signal": false}]));
    let off = prepare(json!([plan, edits, off])).unwrap();
    assert!(off.topology().edge_layers.junctions.is_none());
    assert!(!signal_flags(off.topology()).contains(&place));
}

/// `apply` puts edits into the dataset and leaves its signals; a restore
/// brings the state before back.
#[test]
fn an_applied_log_keeps_the_signals_of_the_dataset() {
    let base = base();
    let mut manifest = base.manifest.clone();
    manifest.dataset_id.0 = "applied".into();
    write_dataset_manifest(&base.paths, &manifest).unwrap();
    let dataset = EditedDataset {
        manifest: &manifest,
        topology: &base.built.topology,
        context: StreetContext {
            names: Some(&base.built.names),
            heights: None,
        },
    };
    let (arrives, far) = (signal_street(), street(60.0));
    let node = base.built.topology.routing_edge(arrives as usize).to.0;
    let start = base.built.topology.routing_edge(far as usize).from.0;
    let store = MemoryStore::default();
    let log = EditLog {
        store: &store,
        id: "signals",
    };
    let operations = vec![
        json!({"op": "split_edge", "id": "cut", "edge": arrives, "share": 0.5}),
        json!({"op": "add_edge", "points": [{"node": start}, {"node": node}], "structure": "bridge",
               "set": {"highway": "residential"}}),
        json!({"op": "set_node", "node": {"ref": "cut"}, "traffic_signal": true}),
    ];
    let by = Authorship::default();
    log.append(&Step::Edit(operations.clone()), None, &by, None, |_, _| {
        Ok(())
    })
    .unwrap();
    let (applied, updated) =
        apply_to_dataset(&base.paths, &dataset, &log, &Default::default(), |_| {}).unwrap();
    let load = |manifest: &DatasetManifest| {
        read_topology_bundle(&manifest.topology_bundle.as_ref().unwrap().path).unwrap()
    };
    let (old, new) = (
        signal_flags(&base.built.topology),
        signal_flags(&load(&updated)),
    );
    assert!(new.is_superset(&old), "{:?}", old.difference(&new));
    assert_eq!(new.len(), old.len() + 1, "and the one of the edits");
    let planned = prepare(json!([edit(operations.into())])).unwrap();
    assert_eq!(signal_flags(planned.topology()), new);

    let restored = restore_dataset_state(&base.paths, "applied", applied.state_before).unwrap();
    assert_eq!(restored.topology_bundle, manifest.topology_bundle);
    assert_eq!(signal_flags(&load(&restored)), old);
}
