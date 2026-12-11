//! Signals and other junction control in a run.
//!
//! A signal without an entry in the junction table of the network has the
//! cycle and the green share of `traffic`, with a drawn start. The entries of
//! the table become [`JunctionRules`], which exist only for a network that has
//! a table.

use std::collections::BTreeMap;
use std::sync::Arc;

use netweevil_core::{ApproachControl, JunctionTable, SignalTiming};

use crate::context::SimulationReference;
use crate::network::SimNetwork;
use crate::rng::SplitMix64;
use crate::scenario::TrafficModelConfig;

const NO_RULE: u32 = u32::MAX;

/// One random number for each edge with a signal. Signals that the baseline
/// has too get the number that they have there.
fn signal_draws(
    network: &SimNetwork,
    reference: Option<&SimulationReference>,
    seed: u64,
    mut use_draw: impl FnMut(usize, u64),
) {
    let signals = match reference {
        Some(reference) => reference.edge_signal.as_slice(),
        None => network.edge_signal.as_slice(),
    };
    let seed = seed ^ 0x51_67_4a_11;
    let mut mix = SplitMix64::new(seed);
    for edge in 0..network.edge_count() {
        if signals.get(edge).copied().unwrap_or(false) {
            let hash = mix.next_u64();
            if network.edge_signal[edge] {
                use_draw(edge, hash);
            }
        } else if network.edge_signal[edge] {
            let own = (edge as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            use_draw(edge, SplitMix64::new(seed ^ own).next_u64());
        }
    }
}

fn offset_in(cycle_s: f64, draw: u64) -> f32 {
    (draw % (cycle_s.max(1.0) as u64 * 1000)) as f32 / 1000.0
}

/// Seconds that the cycle of each signal is ahead at the start of the run.
pub(crate) fn signal_offsets(
    network: &SimNetwork,
    reference: Option<&SimulationReference>,
    signal_cycle_s: f64,
    seed: u64,
) -> Vec<f32> {
    let mut offsets = vec![0.0f32; network.edge_count()];
    signal_draws(network, reference, seed, |edge, draw| {
        offsets[edge] = offset_in(signal_cycle_s, draw);
    });
    offsets
}

struct SignalRule {
    timing: SignalTiming,
    ahead_s: f64,
    wait_s: f32,
    /// Modes with longer greens, their plan and their mean wait.
    priority: Option<(u16, SignalTiming, f32)>,
}

enum Rule {
    Signal(SignalRule),
    /// Each vehicle stands for this time at the junction.
    Hold(f32),
}

/// The junction table of a network with the settings of a run.
pub(crate) struct JunctionRules {
    edge_rule: Vec<u32>,
    rules: Vec<Rule>,
}

impl JunctionRules {
    pub(crate) fn new(
        network: &SimNetwork,
        reference: Option<&SimulationReference>,
        traffic: &TrafficModelConfig,
        seed: u64,
    ) -> Option<Self> {
        let table: &Arc<JunctionTable> = network.junctions.as_ref()?;
        let mut draws = BTreeMap::new();
        signal_draws(network, reference, seed, |edge, draw| {
            if table.get(edge as u32).is_some() {
                draws.insert(edge as u32, draw);
            }
        });
        // The approaches of one junction follow one clock.
        let mut group_draws = BTreeMap::new();
        for (edge, approach) in table.iter() {
            if let Some(group) = approach.timing.as_ref().and_then(|timing| timing.group) {
                group_draws
                    .entry(group)
                    .or_insert_with(|| draws.get(&edge).copied().unwrap_or(0));
            }
        }
        let mut result = Self {
            edge_rule: vec![NO_RULE; network.edge_count()],
            rules: Vec::new(),
        };
        for (edge, approach) in table.iter() {
            let rule = match approach.control {
                ApproachControl::Signal => {
                    let timing = approach.timing.clone().unwrap_or_else(|| {
                        SignalTiming::simple(
                            traffic.signal_cycle_s.max(1.0),
                            traffic.signal_green_share,
                        )
                    });
                    let draw = match timing.group {
                        Some(group) => group_draws[&group],
                        None => draws.get(&edge).copied().unwrap_or(0),
                    };
                    let ahead_s = match timing.offset_s {
                        Some(offset) => (-offset).rem_euclid(timing.cycle_s),
                        None => f64::from(offset_in(timing.cycle_s, draw)),
                    };
                    let priority = approach.priority.map(|priority| {
                        let longer = timing.with_priority(&priority);
                        let wait_s = longer.expected_wait_s() as f32;
                        (priority.modes, longer, wait_s)
                    });
                    Rule::Signal(SignalRule {
                        wait_s: timing.expected_wait_s() as f32,
                        timing,
                        ahead_s,
                        priority,
                    })
                }
                _ => Rule::Hold(approach.expected_delay_s(0) as f32),
            };
            result.edge_rule[edge as usize] = result.rules.len() as u32;
            result.rules.push(rule);
        }
        Some(result)
    }

    fn rule(&self, edge: usize) -> Option<&Rule> {
        self.rules.get(self.edge_rule[edge] as usize)
    }

    /// Seconds until the signal at the end of `edge` is green for a mode:
    /// `Some(None)` when it is, and `None` without a rule for a signal here.
    pub(crate) fn red_for(&self, edge: usize, t: f64, mode_bit: u16) -> Option<Option<f64>> {
        let Rule::Signal(signal) = self.rule(edge)? else {
            return None;
        };
        let timing = match &signal.priority {
            Some((modes, longer, _)) if modes & mode_bit != 0 => longer,
            _ => &signal.timing,
        };
        let cycle = timing.cycle_s.max(1.0);
        Some(timing.red_for((t + signal.ahead_s) % cycle))
    }

    /// Time that a vehicle stands at the end of `edge` without a signal.
    pub(crate) fn hold_s(&self, edge: usize) -> f32 {
        match self.rule(edge) {
            Some(Rule::Hold(hold_s)) => *hold_s,
            _ => 0.0,
        }
    }

    /// Mean wait at the end of `edge`; `None` without a rule.
    pub(crate) fn expected_wait_s(&self, edge: usize, mode_bit: u16) -> Option<f32> {
        Some(match self.rule(edge)? {
            Rule::Hold(hold_s) => *hold_s,
            Rule::Signal(signal) => match &signal.priority {
                Some((modes, _, wait_s)) if modes & mode_bit != 0 => *wait_s,
                _ => signal.wait_s,
            },
        })
    }
}
