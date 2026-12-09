//! The prepared router bounds its searches; the one-off entry point does not.
//! Both must return the same journeys.

use super::fixtures::*;
use crate::*;

/// Deterministic pseudo-random numbers for the timetable below.
struct Rng(u64);

impl Rng {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % bound
    }
}

/// A 5 x 4 grid of stops ~335 m apart with twelve random lines, each running
/// every 7 to 20 minutes from 07:00 to 10:00.
fn random_feed(seed: u64) -> GtfsFiles {
    let mut rng = Rng(seed);
    let mut stops = Vec::new();
    for row in 0..4 {
        for column in 0..5 {
            stops.push(format!(
                "S{row}{column},S{row}{column},{},{}",
                53.0 + f64::from(row) * 0.003,
                6.0 + f64::from(column) * 0.005
            ));
        }
    }
    let (mut routes, mut trips, mut rows) = (Vec::new(), Vec::new(), Vec::new());
    for line in 0..12 {
        routes.push(format!("L{line},{line},Line {line},3"));
        let mut sequence = Vec::<String>::new();
        while sequence.len() < 4 + rng.next(3) as usize {
            let stop = format!("S{}{}", rng.next(4), rng.next(5));
            if !sequence.contains(&stop) {
                sequence.push(stop);
            }
        }
        let headway = 7 + rng.next(14) as u32;
        let hop = 2 + rng.next(5) as u32;
        let mut start = 7 * 60 + rng.next(10) as u32;
        let mut trip = 0;
        while start < 10 * 60 {
            let trip_id = format!("L{line}T{trip}");
            trips.push(format!("L{line},WEEK,{trip_id},x"));
            for (position, stop) in sequence.iter().enumerate() {
                let minute = start + hop * position as u32;
                let time = format!("{:02}:{:02}:00", minute / 60, minute % 60);
                rows.push(format!("{trip_id},{time},{time},{stop},{}", position + 1));
            }
            start += headway;
            trip += 1;
        }
    }
    fn as_str(items: &[String]) -> Vec<&str> {
        items.iter().map(String::as_str).collect()
    }
    feed(
        &as_str(&stops),
        &as_str(&routes),
        &as_str(&trips),
        &as_str(&rows),
    )
}

#[test]
fn bounded_searches_return_the_unbounded_journeys() {
    for seed in [3, 17, 91] {
        let bundle = import(random_feed(seed), 1);
        let prepared = router(bundle.clone());
        let mut rng = Rng(seed * 7 + 1);
        let mut scheduled = 0;
        for case in 0..120 {
            let arrive_by = case % 2 == 1;
            let mut request = route_request(
                &fixture_datetime(hm(7, 0) + rng.next(150) as u32 * 60),
                arrive_by,
            );
            request.origin.lon = 6.0 + rng.next(5) as f64 * 0.005;
            request.origin.lat = 53.0 + rng.next(4) as f64 * 0.003;
            request.destination.lon = 6.0 + rng.next(5) as f64 * 0.005;
            request.destination.lat = 53.0 + rng.next(4) as f64 * 0.003;
            request.modes.max_transfers = rng.next(4) as u8;
            request.modes.max_transfer_distance_m = [0.0, 400.0, 800.0][rng.next(3) as usize];
            request.alternatives.max_routes = 1 + rng.next(3) as usize;
            request.time.search_window_s = [1800, 3600, 7200][rng.next(3) as usize];

            let expected = execute_transit_route(&bundle, &request).expect("unbounded");
            let actual = prepared.execute_route(&request).expect("bounded");

            assert_eq!(
                serde_json::to_string(&actual).unwrap(),
                serde_json::to_string(&expected).unwrap(),
                "seed {seed} case {case}: {request:?}"
            );
            scheduled += usize::from(actual.outcome == TransitOutcome::Scheduled);
        }
        assert!(scheduled > 30, "seed {seed}: only {scheduled} journeys");
    }
}
