//! The way between two stops, its length, and the time a vehicle takes.

use std::sync::Arc;

use anyhow::Result;
use netweevil_transit::TransitMode;
use netweevil_transit::editor::haversine_m;

use crate::document::{Follow, Running, SpeedProfile};

/// `[lon, lat]` points from one stop to the next.
pub(crate) type Way = Arc<[[f64; 2]]>;

/// How far in metres the end of a given path may be from its stop. The two
/// directions of a line often have different stops at one place.
const PATH_END_M: f64 = 150.0;

/// Finds ways on the networks of the loaded dataset.
pub trait PathFinder: Sync {
    /// The way from one place to another, with both places. The error says why
    /// there is none.
    fn find(&self, follow: &Follow, from: [f64; 2], to: [f64; 2]) -> Result<Vec<[f64; 2]>>;
}

pub(crate) fn distance_m(from: [f64; 2], to: [f64; 2]) -> f64 {
    haversine_m(from[0], from[1], to[0], to[1])
}

pub(crate) fn length_m(points: &[[f64; 2]]) -> f64 {
    points
        .windows(2)
        .map(|pair| distance_m(pair[0], pair[1]))
        .sum()
}

/// A given path between two stops, with the stops as its ends. `None` when it
/// does not join them.
pub(crate) fn joined(path: &[[f64; 2]], from: [f64; 2], to: [f64; 2]) -> Option<Way> {
    let [first, .., last] = path else {
        return None;
    };
    if distance_m(*first, from) > PATH_END_M || distance_m(*last, to) > PATH_END_M {
        return None;
    }
    let near = |a: [f64; 2], b: [f64; 2]| distance_m(a, b) < 1.5;
    if near(*first, from) && near(*last, to) {
        return Some(path.into());
    }
    let mut points = Vec::with_capacity(path.len() + 2);
    points.push(from);
    let inner = usize::from(near(*first, from))..path.len() - usize::from(near(*last, to));
    points.extend_from_slice(path.get(inner).unwrap_or_default());
    points.push(to);
    Some(points.into())
}

/// Top speed and acceleration of a mode, and its time at a stop.
pub fn mode_profile(mode: TransitMode) -> (SpeedProfile, u32) {
    let profile = |top_speed_kph, acceleration_ms2, margin| SpeedProfile {
        top_speed_kph,
        acceleration_ms2,
        braking_ms2: acceleration_ms2,
        margin,
    };
    match mode {
        TransitMode::Bus => (profile(45.0, 1.0, 0.25), 20),
        TransitMode::Tram => (profile(50.0, 1.0, 0.15), 25),
        TransitMode::Subway => (profile(80.0, 1.0, 0.05), 30),
        TransitMode::Rail => (profile(140.0, 0.5, 0.07), 60),
        TransitMode::Coach => (profile(90.0, 0.7, 0.10), 60),
        TransitMode::Ferry => (profile(25.0, 0.1, 0.05), 180),
        TransitMode::CableCar | TransitMode::Gondola | TransitMode::Funicular => {
            (profile(20.0, 0.5, 0.05), 30)
        }
        TransitMode::Air => (profile(700.0, 1.0, 0.10), 0),
        TransitMode::Other => (profile(40.0, 0.8, 0.10), 30),
    }
}

impl SpeedProfile {
    /// Seconds for a distance from standstill to standstill.
    pub fn running_s(&self, distance_m: f64) -> f64 {
        let top = self.top_speed_kph / 3.6;
        // Distance to reach the top speed and to stop from it.
        let ramps_m = top * top / 2.0 * (1.0 / self.acceleration_ms2 + 1.0 / self.braking_ms2);
        let seconds = if distance_m >= ramps_m {
            top / self.acceleration_ms2 + top / self.braking_ms2 + (distance_m - ramps_m) / top
        } else {
            let (up, down) = (self.acceleration_ms2, self.braking_ms2);
            let peak = (2.0 * distance_m * up * down / (up + down)).sqrt();
            peak / up + peak / down
        };
        seconds * (1.0 + self.margin)
    }
}

/// How long a vehicle takes for a part of its way.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Speed {
    Average(f64),
    Profile(SpeedProfile),
    /// Seconds for each metre, along a way and along a straight line: the
    /// speed that a trip has already.
    Own {
        along: f64,
        straight: f64,
    },
}

impl Speed {
    pub(crate) fn of(running: &Running, mode: TransitMode) -> Self {
        match (running.average_speed_kph, running.speed_profile) {
            (Some(speed), _) => Self::Average(speed),
            (None, Some(profile)) => Self::Profile(profile),
            (None, None) => Self::Profile(mode_profile(mode).0),
        }
    }

    /// The speed of `running` when it gives one, else `own`.
    pub(crate) fn or_own(running: &Running, own: Self) -> Self {
        match (running.average_speed_kph, running.speed_profile) {
            (Some(speed), _) => Self::Average(speed),
            (None, Some(profile)) => Self::Profile(profile),
            (None, None) => own,
        }
    }

    pub(crate) fn seconds(&self, way: Option<&Way>, from: [f64; 2], to: [f64; 2]) -> u32 {
        let metres = || way.map_or_else(|| distance_m(from, to), |way| length_m(way));
        let seconds = match self {
            Self::Average(kph) => metres() / (kph * 1000.0 / 3600.0),
            Self::Profile(profile) => profile.running_s(metres()),
            Self::Own { along, straight } => match way {
                Some(way) => length_m(way) * along,
                None => distance_m(from, to) * straight,
            },
        };
        seconds.round().clamp(1.0, 1e7) as u32
    }
}

/// Time at a stop that names none.
pub(crate) fn default_dwell_s(running: &Running, mode: TransitMode) -> u32 {
    running.default_dwell_s.unwrap_or_else(|| {
        if running.average_speed_kph.is_some() {
            0
        } else {
            mode_profile(mode).1
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_speed_profile_needs_time_to_speed_up_and_to_brake() {
        let profile = SpeedProfile {
            top_speed_kph: 72.0,
            acceleration_ms2: 1.0,
            braking_ms2: 1.0,
            margin: 0.0,
        };
        // 20 s up and 20 s down cover 400 m; the rest is at 20 m/s.
        assert!((profile.running_s(2400.0) - 140.0).abs() < 1e-9);
        assert!((profile.running_s(400.0) - 40.0).abs() < 1e-9);
        assert!((profile.running_s(100.0) - 20.0).abs() < 1e-9);
        let with_margin = SpeedProfile {
            margin: 0.1,
            ..profile
        };
        assert!((with_margin.running_s(400.0) - 44.0).abs() < 1e-9);
    }

    #[test]
    fn a_path_must_join_its_stops() {
        let (from, to) = ([6.0, 53.0], [6.02, 53.0]);
        let path = [[6.0001, 53.0], [6.01, 53.01], [6.0199, 53.0]];
        let way = joined(&path, from, to).unwrap();
        assert_eq!((way[0], way[way.len() - 1]), (from, to));
        assert_eq!(joined(&way, from, to).unwrap(), way);
        assert!(joined(&path, from, [6.2, 53.0]).is_none());
    }
}
