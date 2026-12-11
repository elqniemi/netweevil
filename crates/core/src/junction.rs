//! Control of junctions: what a vehicle meets at the end of an edge.
//!
//! A dataset says only which edges end at a traffic signal
//! ([`crate::EDGE_FLAG_TARGET_TRAFFIC_SIGNAL`]). A [`JunctionTable`] says more
//! about listed approaches: the plan of a signal, transit priority, or another
//! kind of control. Routing costs and both simulation engines read the same
//! table. An approach in the table has the flag
//! [`crate::EDGE_FLAG_JUNCTION_CONTROL`], so that searches look at the table
//! only for these edges.

use crate::{EDGE_FLAG_JUNCTION_CONTROL, EDGE_FLAG_TARGET_TRAFFIC_SIGNAL};

/// Cycle and green share of a signal without a plan.
pub const DEFAULT_SIGNAL_CYCLE_S: f64 = 60.0;
pub const DEFAULT_SIGNAL_GREEN_SHARE: f64 = 0.55;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApproachControl {
    Signal,
    /// The vehicle stops and waits for a gap.
    Stop,
    /// The vehicle gives way to the other approaches.
    GiveWay,
    /// The vehicle gives way to the traffic on a roundabout.
    Roundabout,
}

impl ApproachControl {
    /// Mean delay of an approach without a signal, in seconds.
    fn default_delay_s(self) -> f64 {
        match self {
            Self::Signal => 0.0,
            Self::Stop => 8.0,
            Self::GiveWay => 4.0,
            Self::Roundabout => 5.0,
        }
    }

    /// Part of the saturation flow of a lane that can enter the junction.
    pub fn capacity_factor(self) -> f32 {
        match self {
            Self::Signal => 1.0,
            Self::Stop => 0.5,
            Self::GiveWay => 0.7,
            Self::Roundabout => 0.75,
        }
    }
}

/// The fixed plan of one approach. Times count from the start of the cycle.
#[derive(Debug, Clone, PartialEq)]
pub struct SignalTiming {
    pub cycle_s: f64,
    /// `(start, end)` of each green, in order and without overlap.
    pub green: Vec<(f64, f64)>,
    /// Time at which a cycle starts. Without it a simulation draws one.
    pub offset_s: Option<f64>,
    /// Approaches with the same number share a drawn start.
    pub group: Option<u32>,
}

impl SignalTiming {
    /// One green at the start of the cycle.
    pub fn simple(cycle_s: f64, green_share: f64) -> Self {
        Self {
            cycle_s,
            green: vec![(0.0, cycle_s * green_share)],
            offset_s: None,
            group: None,
        }
    }

    /// Seconds from `phase` until the signal is green; `None` when it is.
    pub fn red_for(&self, phase: f64) -> Option<f64> {
        let mut next = self.green.first()?.0 + self.cycle_s;
        for &(start, end) in &self.green {
            if phase < start {
                next = start;
                break;
            }
            if phase <= end {
                return None;
            }
        }
        Some(next - phase)
    }

    /// Mean wait of a vehicle that arrives at a random time.
    pub fn expected_wait_s(&self) -> f64 {
        let Some(&(first, _)) = self.green.first() else {
            return self.cycle_s;
        };
        let next = self.green.iter().skip(1).map(|green| green.0);
        let reds = self
            .green
            .iter()
            .zip(next.chain([first + self.cycle_s]))
            .map(|(green, next)| (next - green.1).max(0.0));
        reds.map(|red| red * red).sum::<f64>() / (2.0 * self.cycle_s)
    }

    /// This plan for a vehicle with priority.
    pub fn with_priority(&self, priority: &SignalPriority) -> Self {
        let mut windows = self
            .green
            .iter()
            .map(|&(start, end)| (start - priority.early_green_s, end + priority.extension_s))
            .collect::<Vec<_>>();
        if windows
            .iter()
            .any(|(start, end)| end - start >= self.cycle_s)
        {
            windows = vec![(0.0, self.cycle_s)];
        } else {
            // Greens that pass the ends of the cycle continue at the other end.
            for index in 0..windows.len() {
                let (start, end) = windows[index];
                if start < 0.0 {
                    windows.push((start + self.cycle_s, self.cycle_s));
                }
                if end > self.cycle_s {
                    windows.push((0.0, end - self.cycle_s));
                }
                windows[index] = (start.max(0.0), end.min(self.cycle_s));
            }
            windows.sort_by(|a, b| a.0.total_cmp(&b.0));
            windows.dedup_by(|next, known| {
                let joins = next.0 <= known.1;
                if joins {
                    known.1 = known.1.max(next.1);
                }
                joins
            });
        }
        Self {
            green: windows,
            ..self.clone()
        }
    }
}

/// Longer greens for some modes. The other approaches keep their greens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SignalPriority {
    /// `AccessMask` bits.
    pub modes: u16,
    /// The green starts this much earlier for a vehicle with priority.
    pub early_green_s: f64,
    /// The green stays this much longer.
    pub extension_s: f64,
}

/// One edge and the control at its end.
#[derive(Debug, Clone, PartialEq)]
pub struct Approach {
    pub control: ApproachControl,
    /// Plan of a signal; without one it has the general settings.
    pub timing: Option<SignalTiming>,
    pub priority: Option<SignalPriority>,
    /// A stated mean delay in seconds, in place of the one of the model.
    pub delay_s: Option<f64>,
}

impl Approach {
    pub fn new(control: ApproachControl) -> Self {
        Self {
            control,
            timing: None,
            priority: None,
            delay_s: None,
        }
    }

    /// Mean delay for a mode in seconds.
    pub fn expected_delay_s(&self, mode_bit: u16) -> f64 {
        if let Some(delay) = self.delay_s {
            return delay;
        }
        if self.control != ApproachControl::Signal {
            return self.control.default_delay_s();
        }
        let priority = self
            .priority
            .as_ref()
            .filter(|priority| priority.modes & mode_bit != 0);
        let wait = |timing: &SignalTiming| match priority {
            Some(priority) => timing.with_priority(priority).expected_wait_s(),
            None => timing.expected_wait_s(),
        };
        match &self.timing {
            Some(timing) => wait(timing),
            None => wait(&default_timing()),
        }
    }
}

fn default_timing() -> SignalTiming {
    SignalTiming::simple(DEFAULT_SIGNAL_CYCLE_S, DEFAULT_SIGNAL_GREEN_SHARE)
}

/// The controlled approaches of a network, by rising edge.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JunctionTable {
    edges: Vec<u32>,
    approaches: Vec<Approach>,
    /// Per approach: modes with priority, and the signal penalties that the
    /// delay counts as, for other modes and for these.
    factors: Vec<(u16, f64, f64)>,
}

impl JunctionTable {
    /// `approaches` by rising edge, each edge once.
    pub fn new(approaches: impl IntoIterator<Item = (u32, Approach)>) -> Self {
        let mut table = Self::default();
        let normal = default_timing().expected_wait_s();
        for (edge, approach) in approaches {
            debug_assert!(table.edges.last().is_none_or(|last| *last < edge));
            let modes = approach.priority.map_or(0, |priority| priority.modes);
            table.factors.push((
                modes,
                approach.expected_delay_s(0) / normal,
                approach.expected_delay_s(modes) / normal,
            ));
            table.edges.push(edge);
            table.approaches.push(approach);
        }
        table
    }

    pub fn is_empty(&self) -> bool {
        self.edges.is_empty()
    }

    pub fn get(&self, edge: u32) -> Option<&Approach> {
        let index = self.edges.binary_search(&edge).ok()?;
        Some(&self.approaches[index])
    }

    pub fn iter(&self) -> impl Iterator<Item = (u32, &Approach)> {
        self.edges.iter().copied().zip(&self.approaches)
    }

    /// The delay of an approach in signal penalties of a profile: 1 for a
    /// signal with the default plan.
    pub fn penalty_factor(&self, edge: u32, mode_bit: u16) -> f64 {
        self.edges.binary_search(&edge).map_or(0.0, |index| {
            let (modes, other, priority) = self.factors[index];
            if modes & mode_bit != 0 {
                priority
            } else {
                other
            }
        })
    }
}

/// Turn time for what is at the end of `edge`, whose flags are `flags`, when
/// the profile gives a signal `signal_penalty_s`.
#[inline]
pub fn junction_penalty_s(
    table: Option<&JunctionTable>,
    flags: u32,
    edge: usize,
    mode_bit: u16,
    signal_penalty_s: f64,
) -> f64 {
    if flags & (EDGE_FLAG_TARGET_TRAFFIC_SIGNAL | EDGE_FLAG_JUNCTION_CONTROL) == 0 {
        return 0.0;
    }
    match table {
        Some(table) if flags & EDGE_FLAG_JUNCTION_CONTROL != 0 => {
            signal_penalty_s * table.penalty_factor(edge as u32, mode_bit)
        }
        _ => signal_penalty_s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greens_give_the_wait_and_the_next_start() {
        let simple = SignalTiming::simple(60.0, 0.55);
        assert_eq!(simple.red_for(10.0), None);
        assert_eq!(simple.red_for(40.0), Some(20.0));
        assert!((simple.expected_wait_s() - 27.0 * 27.0 / 120.0).abs() < 1e-12);

        let priority = SignalPriority {
            modes: 8,
            early_green_s: 10.0,
            extension_s: 5.0,
        };
        let longer = simple.with_priority(&priority);
        assert_eq!(longer.green, [(0.0, 38.0), (50.0, 60.0)]);
        assert_eq!(longer.red_for(40.0), Some(10.0));
        assert_eq!(longer.red_for(55.0), None);
        assert!((longer.expected_wait_s() - 12.0 * 12.0 / 120.0).abs() < 1e-9);

        let second = SignalTiming {
            green: vec![(40.0, 55.0)],
            ..simple.clone()
        };
        assert_eq!(second.red_for(10.0), Some(30.0));
        assert_eq!(second.red_for(58.0), Some(42.0));

        let mut approach = Approach::new(ApproachControl::Signal);
        approach.priority = Some(priority);
        let table = JunctionTable::new([(4, approach)]);
        assert_eq!(table.penalty_factor(4, 1), 1.0);
        assert!(table.penalty_factor(4, 8) < 0.3);
    }
}
