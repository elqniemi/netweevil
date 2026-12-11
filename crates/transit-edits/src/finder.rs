//! Finds the ways of new lines on the street graph and the tracks of the
//! loaded dataset.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use netweevil_profile::{ReturnConfig, ReturnGeometry};
use netweevil_query::{LabeledPoint, PreparedRoutingEngine, RouteRequest};

use crate::document::{Follow, FollowNetwork};
use crate::running::PathFinder;
use crate::tracks::TrackNetwork;

/// Ways that stay known. A line editor asks for the same ones again after each
/// change of one stop.
const KNOWN_WAYS: usize = 20_000;

type WayKey = (String, [u64; 4]);
type FoundWay = Result<Arc<Vec<[f64; 2]>>, String>;

/// Ways that were found before, for one host.
#[derive(Default)]
pub struct WayCache {
    ways: Mutex<HashMap<WayKey, FoundWay>>,
}

impl WayCache {
    /// Drops the ways, for another dataset.
    pub fn clear(&self) {
        self.ways.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

type EngineOf<'a> = dyn Fn(&str) -> Result<Arc<PreparedRoutingEngine>> + Sync + 'a;
type TracksOf<'a> = dyn Fn() -> Result<Arc<TrackNetwork>> + Sync + 'a;

/// A [`PathFinder`] on the routing engines of a host.
pub struct NetworkFinder<'a> {
    /// Names the dataset, so that a way is not used on another one.
    pub dataset_id: &'a str,
    /// The engine of a profile.
    pub streets: &'a EngineOf<'a>,
    pub tracks: &'a TracksOf<'a>,
    pub known: &'a WayCache,
}

impl PathFinder for NetworkFinder<'_> {
    fn find(&self, follow: &Follow, from: [f64; 2], to: [f64; 2]) -> Result<Vec<[f64; 2]>> {
        let network = match follow.network {
            FollowNetwork::Rail => "rail",
            FollowNetwork::Streets => follow.profile_id.as_deref().unwrap_or_default(),
        };
        let place = [from[0], from[1], to[0], to[1]].map(f64::to_bits);
        let key = (
            format!("{}/{:?}/{network}", self.dataset_id, follow.network),
            place,
        );
        let known = {
            let ways = self.known.ways.lock().unwrap_or_else(|e| e.into_inner());
            ways.get(&key).cloned()
        };
        let found = known.unwrap_or_else(|| {
            let found = match follow.network {
                FollowNetwork::Rail => (self.tracks)().and_then(|tracks| tracks.find(from, to)),
                FollowNetwork::Streets => {
                    (self.streets)(network).and_then(|engine| street_way(&engine, from, to))
                }
            };
            let found = found.map(Arc::new).map_err(|error| format!("{error:#}"));
            let mut ways = self.known.ways.lock().unwrap_or_else(|e| e.into_inner());
            if ways.len() >= KNOWN_WAYS {
                ways.clear();
            }
            ways.insert(key, found.clone());
            found
        });
        found
            .map(|way| way.to_vec())
            .map_err(|error| anyhow!(error))
    }
}

fn street_way(
    engine: &PreparedRoutingEngine,
    from: [f64; 2],
    to: [f64; 2],
) -> Result<Vec<[f64; 2]>> {
    let point = |id: &str, [lon, lat]: [f64; 2]| LabeledPoint {
        id: id.to_owned(),
        lon,
        lat,
        z: None,
    };
    let route = engine.execute_route(&RouteRequest {
        route_id: "line".to_owned(),
        origin: point("from", from),
        destination: point("to", to),
        snap: Default::default(),
        connectivity: Default::default(),
        fallback: Default::default(),
        returns: ReturnConfig {
            geometry: ReturnGeometry::Full,
            ..ReturnConfig::default()
        },
        alternatives: Default::default(),
        temporal: Default::default(),
    })?;
    let points = route.geometry.context("the route has no geometry")?;
    let mut way = vec![from];
    way.extend(points.iter().map(|point| [point[0], point[1]]));
    way.push(to);
    way.dedup();
    Ok(way)
}
