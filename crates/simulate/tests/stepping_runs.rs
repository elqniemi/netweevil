//! Runs that their caller advances slice by slice: the result is the one
//! of a run in one go, and a run can be paused, stepped, changed and
//! cancelled between two slices.

mod support;

use netweevil_simulate::{
    Advance, AssignmentConfig, EngineKind, SimRunState, SimulationCommand, SimulationRun, Slice,
};
use support::*;

fn start(scenario: SimulationScenario) -> SimulationRun {
    SimulationRunner::new(scenario, grid_engine().topology_arc(), profiles())
        .expect("runner builds")
        .start()
}

/// Departures over ten minutes with random ends, rerouting and bins.
fn busy_scenario(engine: EngineKind) -> SimulationScenario {
    let mut scenario = base_scenario(120);
    scenario.time.engine = engine;
    scenario.time.duration_s = 900.0;
    scenario.fleets[0].demand.origins = EndpointDistribution::RandomBounds;
    scenario.fleets[0].departures = DepartureConfig::Uniform {
        start_s: 0.0,
        end_s: 600.0,
    };
    scenario.fleets[0].behavior.alternative_route_share = 0.4;
    scenario
}

/// Everything of a result but the time it took to compute.
fn digest(result: &SimulationResult) -> String {
    let mut value = serde_json::to_value(result).expect("serializes");
    fn strip(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(fields) => {
                fields.remove("wall_time_ms");
                fields.values_mut().for_each(strip);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut value);
    value.to_string()
}

fn finish(run: &mut SimulationRun, slice: Slice) -> (SimulationResult, usize) {
    let mut slices = 0;
    loop {
        slices += 1;
        match run.advance(slice) {
            Advance::Finished(result) => return (result.expect("run succeeds"), slices),
            Advance::Running => {}
            Advance::Paused => panic!("nothing paused the run"),
        }
    }
}

#[test]
fn a_sliced_run_gives_the_result_of_a_run_in_one_go() {
    for engine in [EngineKind::Tick, EngineKind::Queue] {
        let whole = digest(&run(busy_scenario(engine)));
        for slice in [
            Slice {
                sim_s: Some(7.0),
                wall_ms: None,
            },
            // A turn after every step and after every batch of routes.
            Slice {
                sim_s: None,
                wall_ms: Some(0),
            },
        ] {
            let (result, slices) = finish(&mut start(busy_scenario(engine)), slice);
            assert!(slices > 50, "{engine:?}: {slices} slices");
            assert!(digest(&result) == whole, "{engine:?} {slice:?} differs");
        }
    }
}

#[test]
fn a_sliced_assignment_gives_the_result_of_one_in_one_go() {
    let mut scenario = busy_scenario(EngineKind::Queue);
    scenario.assignment = Some(AssignmentConfig {
        max_iterations: 3,
        target_gap: 0.0,
        ..serde_json::from_str("{}").expect("defaults")
    });
    let whole = digest(&run(scenario.clone()));
    let (result, _) = finish(
        &mut start(scenario),
        Slice {
            sim_s: Some(60.0),
            wall_ms: None,
        },
    );
    assert_eq!(result.assignment.as_ref().unwrap().iterations.len(), 3);
    assert!(digest(&result) == whole);
}

#[test]
fn a_run_pauses_steps_and_resumes_where_it_was() {
    for engine in [EngineKind::Tick, EngineKind::Queue] {
        let whole = digest(&run(busy_scenario(engine)));
        let mut run = start(busy_scenario(engine));
        let handle = run.handle();
        let unlimited = Slice::default();
        assert!(matches!(
            run.advance(Slice {
                sim_s: Some(120.0),
                wall_ms: None
            }),
            Advance::Running
        ));
        assert_eq!(handle.status().sim_time_s, 120.0);

        handle.send(SimulationCommand::Pause);
        assert!(matches!(run.advance(unlimited), Advance::Paused));
        assert!(matches!(run.advance(unlimited), Advance::Paused));
        let status = handle.status();
        assert_eq!(status.state, SimRunState::Paused);
        assert_eq!(status.sim_time_s, 120.0, "{engine:?}");

        // A step of 7 s ends between two recorded frames; the positions at
        // that moment are there all the same.
        handle.send(SimulationCommand::Step { seconds: 7.0 });
        assert!(matches!(run.advance(unlimited), Advance::Paused));
        let status = handle.status();
        assert_eq!(status.state, SimRunState::Paused);
        assert_eq!(status.sim_time_s, 127.0, "{engine:?}");
        let now = handle.current_frame().expect("positions");
        assert_eq!(now.t, 127.0);
        assert_eq!(now.active_total, status.agents_active);
        assert!(now.active_total > 0);

        // A step across several slices stops at the same place.
        handle.send(SimulationCommand::Step { seconds: 10.0 });
        let short = Slice {
            sim_s: Some(3.0),
            wall_ms: None,
        };
        let mut slices = 1;
        while matches!(run.advance(short), Advance::Running) {
            slices += 1;
        }
        assert_eq!(slices, 4);
        assert_eq!(handle.status().sim_time_s, 137.0);

        handle.send(SimulationCommand::Resume);
        let (result, _) = finish(&mut run, unlimited);
        assert_eq!(handle.status().state, SimRunState::Completed);
        assert!(digest(&result) == whole, "{engine:?}: a pause changed it");

        // The final status has the final counts of the fleet.
        let fleet = &handle.status().fleets[0];
        assert_eq!(fleet.arrived, result.summary.agents_arrived, "{engine:?}");
        assert_eq!(fleet.reroutes, result.summary.total_reroutes);
        assert!(fleet.arrived > 0);
    }
}

#[test]
fn a_step_is_only_for_a_paused_run() {
    let mut run = start(busy_scenario(EngineKind::Tick));
    let handle = run.handle();
    handle.send(SimulationCommand::Step { seconds: 5.0 });
    assert!(matches!(
        run.advance(Slice {
            sim_s: Some(60.0),
            wall_ms: None
        }),
        Advance::Running
    ));
    assert_eq!(handle.status().sim_time_s, 60.0);
}

#[test]
fn a_resume_during_a_step_runs_on_and_a_pause_ends_it() {
    for engine in [EngineKind::Tick, EngineKind::Queue] {
        let mut run = start(busy_scenario(engine));
        let handle = run.handle();
        let minute = Slice {
            sim_s: Some(60.0),
            wall_ms: None,
        };
        assert!(matches!(run.advance(minute), Advance::Running));
        handle.send(SimulationCommand::Pause);
        assert!(matches!(run.advance(minute), Advance::Paused));

        handle.send(SimulationCommand::Step { seconds: 90.0 });
        assert!(matches!(run.advance(minute), Advance::Running));
        handle.send(SimulationCommand::Pause);
        assert!(matches!(run.advance(minute), Advance::Paused));
        assert_eq!(handle.status().sim_time_s, 120.0, "{engine:?}");

        // Both commands in one slice.
        handle.send(SimulationCommand::Step { seconds: 30.0 });
        handle.send(SimulationCommand::Resume);
        assert!(matches!(run.advance(minute), Advance::Running));
        assert_eq!(handle.status().sim_time_s, 180.0, "{engine:?}");
        finish(&mut run, Slice::default());
    }
}

#[test]
fn changes_and_a_cancel_take_effect_between_slices() {
    for engine in [EngineKind::Tick, EngineKind::Queue] {
        let mut run = start(busy_scenario(engine));
        let handle = run.handle();
        let minute = Slice {
            sim_s: Some(60.0),
            wall_ms: None,
        };
        assert!(matches!(run.advance(minute), Advance::Running));
        handle.send(SimulationCommand::Pause);
        assert!(matches!(run.advance(minute), Advance::Paused));
        // The status shows a change made during the pause.
        handle.send(SimulationCommand::SetGlobalSpeedFactor { factor: 0.5 });
        assert!(matches!(run.advance(minute), Advance::Paused));
        assert_eq!(handle.status().global_speed_factor, 0.5);

        handle.send(SimulationCommand::Cancel);
        let Advance::Finished(result) = run.advance(minute) else {
            panic!("a cancelled run ends in the next slice");
        };
        let result = result.expect("a cancelled run has a result");
        assert!(result.summary.cancelled);
        assert_eq!(result.summary.simulated_s, 60.0);
        assert_eq!(result.summary.agents_total, 120);
        assert_eq!(handle.status().state, SimRunState::Cancelled);
    }
}

#[test]
fn a_cancel_stops_the_routing_of_departures() {
    for engine in [EngineKind::Tick, EngineKind::Queue] {
        let mut run = start(busy_scenario(engine));
        let turn = Slice {
            sim_s: None,
            wall_ms: Some(0),
        };
        assert!(matches!(run.advance(turn), Advance::Running));
        run.handle().send(SimulationCommand::Cancel);
        let Advance::Finished(result) = run.advance(turn) else {
            panic!("a cancelled run ends in the next slice");
        };
        let summary = result.expect("result").summary;
        assert!(summary.cancelled);
        assert_eq!(summary.agents_total, 120, "{engine:?}");
        assert_eq!(summary.agents_never_departed, 120, "{engine:?}");
    }
}

#[test]
fn a_run_on_its_own_thread_steps_too() {
    let runner = SimulationRunner::new(
        busy_scenario(EngineKind::Tick),
        grid_engine().topology_arc(),
        profiles(),
    )
    .expect("runner builds");
    let handle = runner.handle();
    // Both wait in the inbox when the run begins.
    handle.send(SimulationCommand::Pause);
    handle.send(SimulationCommand::Step { seconds: 30.0 });
    let thread = std::thread::spawn(move || runner.run());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while handle.status().state != SimRunState::Paused || handle.status().sim_time_s < 30.0 {
        assert!(std::time::Instant::now() < deadline, "the run never paused");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(handle.status().sim_time_s, 30.0);
    handle.send(SimulationCommand::Resume);
    let result = thread.join().expect("thread").expect("run succeeds");
    assert!(!result.summary.cancelled);
}
