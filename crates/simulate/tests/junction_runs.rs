//! Junction control in both engines, and the reference of a baseline run.

mod support;

use netweevil_core::{Approach, ApproachControl, SignalPriority, SignalTiming};
use netweevil_query::NetworkPatchBuilder;
use netweevil_simulate::EngineKind;
use support::*;

/// The grid with the same control at every approach of the inner junctions.
fn grid_with(approach: Approach) -> Arc<TopologyBundle> {
    let topology = grid_engine().topology_arc();
    let mut patch = NetworkPatchBuilder::new(topology.clone());
    for edge in 0..topology.edge_count() {
        let node = topology.routing_edge(edge).to.0 as usize;
        let (x, y) = (node % GRID, node / GRID);
        if (1..GRID - 1).contains(&x) && (1..GRID - 1).contains(&y) {
            patch.set_approach(edge as u32, Some(approach.clone()));
        }
    }
    patch.build().unwrap().topology().clone()
}

fn scenario(engine: EngineKind) -> SimulationScenario {
    let mut scenario = base_scenario(60);
    scenario.time.engine = engine;
    scenario.fleets[0].departures = DepartureConfig::Uniform {
        start_s: 0.0,
        end_s: 600.0,
    };
    scenario
}

fn runner(scenario: SimulationScenario, topology: &Arc<TopologyBundle>) -> SimulationRunner {
    SimulationRunner::new(scenario, topology.clone(), profiles()).unwrap()
}

/// The moves of every agent and the use of every edge.
fn moves(result: &SimulationResult) -> String {
    serde_json::to_string(&(&result.trajectories, &result.edge_usage, &result.fleets)).unwrap()
}

fn travel_time(scenario: &SimulationScenario, topology: &Arc<TopologyBundle>) -> f64 {
    let result = runner(scenario.clone(), topology).run().unwrap();
    assert_eq!(result.summary.agents_arrived, 60);
    result.fleets[0].mean_travel_time_s.unwrap()
}

const ENGINES: [EngineKind; 2] = [EngineKind::Tick, EngineKind::Queue];

#[test]
fn a_plan_on_every_signal_equals_the_traffic_settings() {
    let signal = Approach::new(ApproachControl::Signal);
    let plain = grid_with(signal.clone());
    let planned = grid_with(Approach {
        timing: Some(SignalTiming::simple(90.0, 0.3)),
        ..signal
    });
    for engine in ENGINES {
        let mut settings = scenario(engine);
        settings.traffic.signal_cycle_s = 90.0;
        settings.traffic.signal_green_share = 0.3;
        let expected = runner(settings, &plain).run().unwrap();
        let found = runner(scenario(engine), &planned).run().unwrap();
        assert_eq!(moves(&found), moves(&expected), "{engine:?}");
        let before = runner(scenario(engine), &plain).run().unwrap();
        assert_ne!(moves(&found), moves(&before), "{engine:?} shows the plan");
    }
}

#[test]
fn control_and_priority_change_the_travel_time() {
    let free = grid_engine().topology_arc();
    let stops = grid_with(Approach::new(ApproachControl::Stop));
    let signals = Approach {
        timing: Some(SignalTiming::simple(90.0, 0.3)),
        ..Approach::new(ApproachControl::Signal)
    };
    let priority = grid_with(Approach {
        priority: Some(SignalPriority {
            modes: AccessMask::CAR,
            early_green_s: 20.0,
            extension_s: 20.0,
        }),
        ..signals.clone()
    });
    let signals = grid_with(signals);
    for engine in ENGINES {
        let scenario = scenario(engine);
        let without = travel_time(&scenario, &free);
        // The trips pass five junctions and stand 8 s at each.
        let stopped = travel_time(&scenario, &stops) - without;
        assert!((38.0..60.0).contains(&stopped), "{engine:?}: {stopped}");
        let (normal, longer) = (
            travel_time(&scenario, &signals),
            travel_time(&scenario, &priority),
        );
        assert!(
            without < longer && longer + 10.0 < normal,
            "{engine:?}: free {without}, priority {longer}, signals {normal}"
        );
    }
}

/// The reference of an equal run changes nothing, and agents keep their
/// numbers when another fleet comes first.
#[test]
fn a_reference_keeps_the_draws_of_the_baseline() {
    let topology = grid_with(Approach::new(ApproachControl::Signal));
    for engine in ENGINES {
        let base = runner(scenario(engine), &topology).keep_agents();
        let reference = Arc::new(base.reference());
        let handle = base.handle();
        let expected = base.run().unwrap();
        let agents = handle.take_agents();
        assert_eq!(agents.len(), 60);

        let same = runner(scenario(engine), &topology).with_reference(reference.clone());
        assert_eq!(moves(&same.run().unwrap()), moves(&expected), "{engine:?}");

        let mut more = scenario(engine);
        let mut first = more.fleets[0].clone();
        first.fleet_id = "extra".into();
        first.agent_count = 5;
        // Far from the others, so that they do not meet.
        first.demand.origins = point(0, 0);
        first.demand.destinations = point(1, 0);
        more.fleets.insert(0, first);
        let run = runner(more, &topology)
            .with_reference(reference)
            .keep_agents();
        let handle = run.handle();
        run.run().unwrap();
        let kept = handle.take_agents();
        assert_eq!(kept.len(), 65);
        for agent in &agents {
            let found = kept.iter().find(|a| a.plan_id == agent.plan_id).unwrap();
            assert_eq!(found.fleet, 1);
            if engine == EngineKind::Queue {
                assert_eq!(found.arrive_s, agent.arrive_s);
            }
        }
    }
}
