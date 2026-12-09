//! Link results of the queue engine: totals of the network and flow,
//! density, speed, queue and travel time of each link per interval, with
//! CSV and GeoJSON exports.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::links::LinkGraph;
use crate::network::SimNetwork;

/// Totals of a queue run over the analysis period.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkTotals {
    pub engine: String,
    /// Links of the simulation network.
    pub links: u32,
    pub vehicle_km: f64,
    pub vehicle_hours: f64,
    /// Travel time above free flow.
    pub delay_hours: f64,
    pub mean_speed_kph: f64,
    pub link_traversals: u64,
    /// Events that the engine processed.
    pub events: u64,
    /// Largest number of agents on the network at one time.
    pub max_active: u32,
    /// Vehicles that moved on after `stuck_time_s` without space ahead.
    pub stuck_releases: u64,
    /// Agents removed because a closure left them no route.
    pub stranded: u32,
}

/// A link that appears in the intervals.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LinkRef {
    pub link: u32,
    pub first_edge: u32,
    pub last_edge: u32,
    pub edges: u32,
    pub length_m: f32,
}

/// Columns of one interval; entry `i` of each column belongs to
/// `link[i]`. Only links with traffic in the interval appear.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LinkInterval {
    pub start_s: f64,
    pub end_s: f64,
    pub link: Vec<u32>,
    /// Vehicles that entered and left the link.
    pub entered: Vec<u32>,
    pub exited: Vec<u32>,
    /// Mean PCU on the link.
    pub mean_occupancy_pcu: Vec<f32>,
    /// Mean time on the link of the vehicles that left it; 0 without one.
    pub mean_travel_time_s: Vec<f32>,
    /// Longest queue at the link end, in vehicles.
    pub max_queue: Vec<u32>,
    /// CO2 of the vehicles that left the link; 0 without `output.emissions`.
    pub co2_g: Vec<f32>,
}

impl LinkInterval {
    pub(crate) fn new(start_s: f64, end_s: f64, capacity: usize) -> Self {
        Self {
            start_s,
            end_s,
            link: Vec::with_capacity(capacity),
            entered: Vec::with_capacity(capacity),
            exited: Vec::with_capacity(capacity),
            mean_occupancy_pcu: Vec::with_capacity(capacity),
            mean_travel_time_s: Vec::with_capacity(capacity),
            max_queue: Vec::with_capacity(capacity),
            co2_g: Vec::with_capacity(capacity),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LinkIntervals {
    /// The links of the intervals, by rising `link`.
    pub links: Vec<LinkRef>,
    pub intervals: Vec<LinkInterval>,
}

impl LinkIntervals {
    pub(crate) fn new(
        graph: &LinkGraph,
        _network: &SimNetwork,
        intervals: Vec<LinkInterval>,
    ) -> Self {
        let mut seen = vec![false; graph.link_count()];
        for interval in &intervals {
            for &link in &interval.link {
                seen[link as usize] = true;
            }
        }
        let links = (0..graph.link_count() as u32)
            .filter(|link| seen[*link as usize])
            .map(|link| LinkRef {
                link,
                first_edge: graph.first_edge(link),
                last_edge: graph.last_edge(link),
                edges: graph.edge_count_of(link) as u32,
                length_m: graph.link_length_m[link as usize],
            })
            .collect();
        Self { links, intervals }
    }

    fn link_ref(&self, link: u32) -> Option<&LinkRef> {
        self.links
            .binary_search_by_key(&link, |entry| entry.link)
            .ok()
            .map(|index| &self.links[index])
    }

    /// One CSV row per link and interval: flow, density, speed, queue and
    /// travel time.
    pub fn to_csv(&self) -> String {
        let mut csv = String::from(
            "start_s,end_s,link_id,first_edge,last_edge,length_m,entered,exited,flow_veh_h,density_pcu_km,mean_travel_time_s,speed_kph,max_queue,co2_g\n",
        );
        for interval in &self.intervals {
            let hours = ((interval.end_s - interval.start_s) / 3600.0).max(1e-9);
            for index in 0..interval.link.len() {
                let Some(link) = self.link_ref(interval.link[index]) else {
                    continue;
                };
                let km = (link.length_m as f64 / 1000.0).max(1e-6);
                let travel_time = interval.mean_travel_time_s[index] as f64;
                let speed_kph = if travel_time > 0.0 {
                    km / travel_time * 3600.0
                } else {
                    0.0
                };
                csv.push_str(&format!(
                    "{},{},{},{},{},{:.1},{},{},{:.1},{:.2},{:.1},{:.1},{},{:.1}\n",
                    interval.start_s,
                    interval.end_s,
                    link.link,
                    link.first_edge,
                    link.last_edge,
                    link.length_m,
                    interval.entered[index],
                    interval.exited[index],
                    interval.exited[index] as f64 / hours,
                    interval.mean_occupancy_pcu[index] as f64 / km,
                    travel_time,
                    speed_kph,
                    interval.max_queue[index],
                    interval.co2_g[index],
                ));
            }
        }
        csv
    }

    /// One GeoJSON line per link with its totals over all intervals and
    /// its slowest interval.
    pub fn to_geojson(&self, graph: &LinkGraph, network: &SimNetwork) -> Value {
        #[derive(Default, Clone)]
        struct Total {
            entered: u64,
            exited: u64,
            travel_time_sum_s: f64,
            max_queue: u32,
            co2_g: f64,
            slowest_s: f32,
            peak_exited: u32,
        }
        let mut totals = vec![Total::default(); self.links.len()];
        for interval in &self.intervals {
            for index in 0..interval.link.len() {
                let Ok(slot) = self
                    .links
                    .binary_search_by_key(&interval.link[index], |entry| entry.link)
                else {
                    continue;
                };
                let total = &mut totals[slot];
                total.entered += interval.entered[index] as u64;
                total.exited += interval.exited[index] as u64;
                total.travel_time_sum_s +=
                    interval.mean_travel_time_s[index] as f64 * interval.exited[index] as f64;
                total.max_queue = total.max_queue.max(interval.max_queue[index]);
                total.co2_g += interval.co2_g[index] as f64;
                total.slowest_s = total.slowest_s.max(interval.mean_travel_time_s[index]);
                total.peak_exited = total.peak_exited.max(interval.exited[index]);
            }
        }
        let interval_hours = self
            .intervals
            .first()
            .map(|interval| (interval.end_s - interval.start_s) / 3600.0)
            .unwrap_or(1.0)
            .max(1e-9);
        let features: Vec<Value> = self
            .links
            .iter()
            .zip(&totals)
            .map(|(link, total)| {
                let km = (link.length_m as f64 / 1000.0).max(1e-6);
                let mean_s = if total.exited > 0 {
                    total.travel_time_sum_s / total.exited as f64
                } else {
                    0.0
                };
                let kph = |seconds: f64| {
                    if seconds > 0.0 {
                        km / seconds * 3600.0
                    } else {
                        0.0
                    }
                };
                json!({
                    "type": "Feature",
                    "geometry": {
                        "type": "LineString",
                        "coordinates": graph.link_polyline(network, link.link),
                    },
                    "properties": {
                        "link_id": link.link,
                        "first_edge": link.first_edge,
                        "last_edge": link.last_edge,
                        "edge_ids": graph.edges(link.link),
                        "length_m": link.length_m,
                        "entered": total.entered,
                        "exited": total.exited,
                        "peak_flow_veh_h": total.peak_exited as f64 / interval_hours,
                        "mean_travel_time_s": mean_s,
                        "mean_speed_kph": kph(mean_s),
                        "slowest_speed_kph": kph(total.slowest_s as f64),
                        "max_queue": total.max_queue,
                        "co2_kg": total.co2_g / 1000.0,
                    }
                })
            })
            .collect();
        json!({
            "type": "FeatureCollection",
            "analysis_kind": "simulation_links",
            "features": features,
        })
    }
}
