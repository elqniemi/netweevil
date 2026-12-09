//! Concatenation segments: constant-size summaries of a stretch of a route
//! that merge in O(1), after Vidal et al. (2013).

/// Schedule summary of consecutive stops.
///
/// `dur` is the least time needed to traverse the stretch, `tw` the time
/// warp that cannot be avoided, and `[early, late]` the start times that
/// achieve both. `release` is the earliest departure from the depot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TimeSeg {
    pub dur: f64,
    pub tw: f64,
    pub early: f64,
    pub late: f64,
    pub release: f64,
}

impl TimeSeg {
    pub(crate) const EMPTY: Self = Self {
        dur: 0.0,
        tw: 0.0,
        early: 0.0,
        late: f64::INFINITY,
        release: 0.0,
    };

    #[inline]
    pub(crate) fn single(service: f64, early: f64, late: f64, release: f64) -> Self {
        Self {
            dur: service,
            tw: 0.0,
            early,
            late,
            release,
        }
    }

    /// The stretch `self`, a leg of `travel`, then `next`.
    #[inline]
    pub(crate) fn merge(&self, next: &Self, travel: f64) -> Self {
        let offset = self.dur - self.tw + travel;
        let wait = (next.early - offset - self.late).max(0.0);
        let warp = (self.early + offset - next.late).max(0.0);
        Self {
            dur: self.dur + next.dur + travel + wait,
            tw: self.tw + next.tw + warp,
            early: (next.early - offset).max(self.early) - wait,
            late: (next.late - offset).min(self.late) + warp,
            release: self.release.max(next.release),
        }
    }

    /// Time warp of a complete route, including a release after the
    /// latest start.
    #[inline]
    pub(crate) fn total_warp(&self) -> f64 {
        self.tw + (self.release - self.late).max(0.0)
    }
}

/// Load summary of consecutive stops in one dimension.
///
/// `d` is the amount that must be on board when the stretch starts, `s`
/// the net change over the stretch and `m` the largest net change after
/// any stop (never below zero). The peak load is `d + m`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct LoadSeg {
    pub d: f64,
    pub s: f64,
    pub m: f64,
}

impl LoadSeg {
    #[inline]
    pub(crate) fn merge(&self, next: &Self) -> Self {
        Self {
            d: self.d + next.d,
            s: self.s + next.s,
            m: self.m.max(self.s + next.m),
        }
    }

    #[inline]
    pub(crate) fn peak(&self) -> f64 {
        self.d + self.m
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_tracks_waiting_and_time_warp() {
        let a = TimeSeg::single(10.0, 0.0, 100.0, 0.0);
        let b = TimeSeg::single(5.0, 50.0, 60.0, 0.0);
        // Leaving a at 100 + 10 + 3 arrives after b closes: warp only when
        // forced, and a start at 37 arrives exactly at 50.
        let ab = a.merge(&b, 3.0);
        assert_eq!(ab.dur, 18.0);
        assert_eq!(ab.tw, 0.0);
        assert_eq!(ab.early, 37.0);
        assert_eq!(ab.late, 47.0);
        let c = TimeSeg::single(0.0, 0.0, 20.0, 0.0);
        let abc = ab.merge(&c, 1.0);
        assert_eq!(abc.tw, 36.0);
    }

    #[test]
    fn load_peak_handles_mixed_pickups_and_deliveries() {
        // Deliver 5, then pick up 3, then pick up 4: peak is 7 at the end.
        let deliver = LoadSeg {
            d: 5.0,
            s: -5.0,
            m: 0.0,
        };
        let pick3 = LoadSeg {
            d: 0.0,
            s: 3.0,
            m: 3.0,
        };
        let pick4 = LoadSeg {
            d: 0.0,
            s: 4.0,
            m: 4.0,
        };
        let all = deliver.merge(&pick3).merge(&pick4);
        assert_eq!(all.peak(), 7.0);
        let reversed = pick4.merge(&pick3).merge(&deliver);
        assert_eq!(reversed.peak(), 12.0);
    }
}
