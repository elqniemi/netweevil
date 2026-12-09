//! MATSim files: `network.xml`, plans (`population_v6`) and `events.xml`.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fmt::Write as _;
use std::io::{BufRead, Write};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::xml::{XmlEvent, XmlReader, clock, escape, number, parse_time};
use super::{CoordSystem, ObservedTrip, usable_edges};
use crate::network::SimNetwork;
use crate::output::AgentTrajectory;
use crate::scenario::TripSpec;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatsimNode {
    pub id: String,
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatsimLink {
    pub id: String,
    pub from: String,
    pub to: String,
    pub length_m: f64,
    pub freespeed_mps: f64,
    /// Vehicles per hour.
    pub capacity: f64,
    pub permlanes: f64,
    pub modes: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MatsimNetwork {
    /// `coordinateReferenceSystem` attribute of the file, when it has one.
    pub crs: Option<String>,
    pub nodes: Vec<MatsimNode>,
    pub links: Vec<MatsimLink>,
}

/// The network of one fleet as MATSim `network.xml`. A link id is a
/// directed edge id and a node id is a node index of the dataset.
pub fn matsim_network_xml(
    network: &SimNetwork,
    speed_table: usize,
    mode: &str,
    crs: CoordSystem,
) -> String {
    let speeds = &network.fleet_freeflow_mps[speed_table];
    let mut used = vec![false; network.node_count()];
    for edge in usable_edges(network, speed_table) {
        used[network.edge_from[edge] as usize] = true;
        used[network.edge_to[edge] as usize] = true;
    }
    let decimals = crs.decimals();
    let mut xml = String::new();
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str("<!DOCTYPE network SYSTEM \"http://www.matsim.org/files/dtd/network_v2.dtd\">\n");
    xml.push_str("<network name=\"netweevil\">\n\t<attributes>\n");
    let _ = writeln!(
        xml,
        "\t\t<attribute name=\"coordinateReferenceSystem\" class=\"java.lang.String\">{}</attribute>",
        crs.epsg()
    );
    xml.push_str("\t</attributes>\n\t<nodes>\n");
    for node in (0..network.node_count()).filter(|node| used[*node]) {
        let (x, y) = crs.forward(network.node_lon[node], network.node_lat[node]);
        let _ = writeln!(
            xml,
            "\t\t<node id=\"{node}\" x=\"{}\" y=\"{}\"/>",
            number(x, decimals),
            number(y, decimals)
        );
    }
    xml.push_str(
        "\t</nodes>\n\t<links capperiod=\"01:00:00\" effectivecellsize=\"7.5\" effectivelanewidth=\"3.75\">\n",
    );
    let mode = escape(mode);
    for edge in usable_edges(network, speed_table) {
        let length = network.edge_length_m[edge].max(0.1) as f64;
        // Lanes from the storage: one vehicle takes 7.5 m of a lane.
        let lanes = (network.edge_storage_pcu[edge] as f64 * 7.5 / length)
            .round()
            .max(1.0);
        let _ = writeln!(
            xml,
            "\t\t<link id=\"{edge}\" from=\"{}\" to=\"{}\" length=\"{}\" freespeed=\"{}\" capacity=\"{}\" permlanes=\"{}\" oneway=\"1\" modes=\"{mode}\"/>",
            network.edge_from[edge],
            network.edge_to[edge],
            number(length, 2),
            number(speeds[edge] as f64, 3),
            number(network.edge_flow_pcu_s[edge] as f64 * 3600.0, 1),
            number(lanes, 1),
        );
    }
    xml.push_str("\t</links>\n</network>\n");
    xml
}

pub fn parse_matsim_network(xml: &str) -> Result<MatsimNetwork> {
    let mut reader = XmlReader::new(xml);
    let mut network = MatsimNetwork::default();
    let mut crs_next = false;
    let mut depth_in_link = false;
    while let Some(event) = reader.next_event()? {
        match event {
            XmlEvent::Start { name, attrs, empty } => match name {
                "node" => network.nodes.push(MatsimNode {
                    id: attrs.require("id", "node")?.to_string(),
                    x: attrs.require_parse("x", "node")?,
                    y: attrs.require_parse("y", "node")?,
                }),
                "link" => {
                    network.links.push(MatsimLink {
                        id: attrs.require("id", "link")?.to_string(),
                        from: attrs.require("from", "link")?.to_string(),
                        to: attrs.require("to", "link")?.to_string(),
                        length_m: attrs.require_parse("length", "link")?,
                        freespeed_mps: attrs.require_parse("freespeed", "link")?,
                        capacity: attrs.require_parse("capacity", "link")?,
                        permlanes: attrs.parse("permlanes", "link")?.unwrap_or(1.0),
                        modes: attrs.get("modes").unwrap_or("car").to_string(),
                    });
                    depth_in_link = !empty;
                }
                "attribute" => {
                    crs_next = !depth_in_link
                        && network.links.is_empty()
                        && network.nodes.is_empty()
                        && attrs.get("name") == Some("coordinateReferenceSystem");
                }
                _ => {}
            },
            XmlEvent::Text(text) => {
                if crs_next {
                    network.crs = Some(text.trim().to_string());
                    crs_next = false;
                }
            }
            XmlEvent::End { name } => {
                if name == "link" {
                    depth_in_link = false;
                }
                crs_next = false;
            }
        }
    }
    if network.links.is_empty() {
        bail!("the MATSim network has no links");
    }
    Ok(network)
}

/// The trips of a run as MATSim plans, one person per agent with one car
/// leg. The route lists the directed edge ids that the agent drove.
pub fn matsim_plans_xml(trajectories: &[AgentTrajectory], mode: &str, crs: CoordSystem) -> String {
    let decimals = crs.decimals();
    let mode = escape(mode);
    let mut xml = String::new();
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(
        "<!DOCTYPE population SYSTEM \"http://www.matsim.org/files/dtd/population_v6.dtd\">\n",
    );
    xml.push_str("<population>\n\t<attributes>\n");
    let _ = writeln!(
        xml,
        "\t\t<attribute name=\"coordinateReferenceSystem\" class=\"java.lang.String\">{}</attribute>",
        crs.epsg()
    );
    xml.push_str("\t</attributes>\n");
    for trajectory in trajectories {
        let (Some(first), Some(last)) = (trajectory.edges.first(), trajectory.edges.last()) else {
            continue;
        };
        let (origin_x, origin_y) = crs.forward(trajectory.origin[0], trajectory.origin[1]);
        let (destination_x, destination_y) =
            crs.forward(trajectory.destination[0], trajectory.destination[1]);
        let _ = writeln!(
            xml,
            "\t<person id=\"{}\">\n\t\t<plan selected=\"yes\">",
            trajectory.agent_id
        );
        let _ = writeln!(
            xml,
            "\t\t\t<activity type=\"origin\" link=\"{first}\" x=\"{}\" y=\"{}\" end_time=\"{}\"/>",
            number(origin_x, decimals),
            number(origin_y, decimals),
            clock(trajectory.depart_s),
        );
        let travel_time = trajectory
            .arrive_s
            .map(|arrive| format!(" trav_time=\"{}\"", clock(arrive - trajectory.depart_s)))
            .unwrap_or_default();
        let _ = writeln!(
            xml,
            "\t\t\t<leg mode=\"{mode}\" dep_time=\"{}\"{travel_time}>",
            clock(trajectory.depart_s)
        );
        let _ = write!(
            xml,
            "\t\t\t\t<route type=\"links\" start_link=\"{first}\" end_link=\"{last}\" distance=\"{}\">",
            number(trajectory.distance_m as f64, 1)
        );
        for (index, edge) in trajectory.edges.iter().enumerate() {
            if index > 0 {
                xml.push(' ');
            }
            let _ = write!(xml, "{edge}");
        }
        xml.push_str("</route>\n\t\t\t</leg>\n");
        let _ = writeln!(
            xml,
            "\t\t\t<activity type=\"destination\" link=\"{last}\" x=\"{}\" y=\"{}\"/>",
            number(destination_x, decimals),
            number(destination_y, decimals),
        );
        xml.push_str("\t\t</plan>\n\t</person>\n");
    }
    xml.push_str("</population>\n");
    xml
}

/// Trips from MATSim plans: one trip for each leg of `mode` in the selected
/// plan of each person, between the activities around it.
///
/// `crs` applies when the file names no coordinate system. With
/// `keep_routes`, a route of numeric link ids becomes the fixed route of the
/// trip; the ids must be directed edge ids of the dataset.
pub fn parse_matsim_plans(
    xml: &str,
    crs: CoordSystem,
    mode: Option<&str>,
    keep_routes: bool,
) -> Result<Vec<TripSpec>> {
    struct Activity {
        point: Option<[f64; 2]>,
        end_s: Option<f64>,
    }
    struct Leg {
        mode: String,
        depart_s: Option<f64>,
        route: Vec<u32>,
    }
    let mut reader = XmlReader::new(xml);
    let mut crs = crs;
    let mut crs_next = false;
    let mut trips = Vec::new();
    let mut person = String::new();
    let mut plans_seen = 0usize;
    let mut plan_active = false;
    let mut plan_selected = false;
    let mut kept_selected = false;
    let mut person_trips: Vec<TripSpec> = Vec::new();
    let mut activities: Vec<Activity> = Vec::new();
    let mut legs: Vec<Leg> = Vec::new();
    let mut in_route = false;
    while let Some(event) = reader.next_event()? {
        match event {
            XmlEvent::Start { name, attrs, empty } => match name {
                "attribute" => {
                    crs_next =
                        person.is_empty() && attrs.get("name") == Some("coordinateReferenceSystem");
                }
                "person" => {
                    person = attrs.require("id", "person")?.to_string();
                    plans_seen = 0;
                    kept_selected = false;
                    person_trips.clear();
                }
                "plan" => {
                    plans_seen += 1;
                    plan_selected = attrs.get("selected") == Some("yes");
                    // The selected plan counts; without one, the first.
                    plan_active = plan_selected || (plans_seen == 1 && !kept_selected);
                    activities.clear();
                    legs.clear();
                }
                "activity" | "act" if plan_active => {
                    let x: Option<f64> = attrs.parse("x", name)?;
                    let y: Option<f64> = attrs.parse("y", name)?;
                    let point = match (x, y) {
                        (Some(x), Some(y)) => {
                            let (lon, lat) = crs.inverse(x, y);
                            Some([lon, lat])
                        }
                        _ => None,
                    };
                    activities.push(Activity {
                        point,
                        end_s: attrs.get("end_time").and_then(parse_time),
                    });
                }
                "leg" if plan_active => {
                    legs.push(Leg {
                        mode: attrs.get("mode").unwrap_or("car").to_string(),
                        depart_s: attrs.get("dep_time").and_then(parse_time),
                        route: Vec::new(),
                    });
                }
                "route" if plan_active => in_route = !empty,
                _ => {}
            },
            XmlEvent::Text(text) => {
                if crs_next {
                    crs = CoordSystem::from_epsg(text.trim()).with_context(|| {
                        format!(
                            "coordinate system '{}' is not supported; use EPSG:4326 or a UTM zone",
                            text.trim()
                        )
                    })?;
                    crs_next = false;
                } else if in_route
                    && keep_routes
                    && let Some(leg) = legs.last_mut()
                {
                    let route: Option<Vec<u32>> =
                        text.split_whitespace().map(|id| id.parse().ok()).collect();
                    leg.route = route.unwrap_or_default();
                }
            }
            XmlEvent::End { name } => match name {
                "route" => in_route = false,
                "attribute" => crs_next = false,
                "plan" if plan_active => {
                    let mut plan_trips = Vec::new();
                    let mut clock_s = 0.0f64;
                    for (index, leg) in legs.iter().enumerate() {
                        let (Some(before), Some(after)) =
                            (activities.get(index), activities.get(index + 1))
                        else {
                            break;
                        };
                        let depart_s = before.end_s.or(leg.depart_s).unwrap_or(clock_s);
                        clock_s = depart_s;
                        if mode.is_some_and(|mode| mode != leg.mode) {
                            continue;
                        }
                        let (Some(origin), Some(destination)) = (before.point, after.point) else {
                            bail!(
                                "person '{person}': an activity has no x and y; plans need coordinates"
                            );
                        };
                        let id = if legs.len() > 1 {
                            format!("{person}_{}", index + 1)
                        } else {
                            person.clone()
                        };
                        plan_trips.push(TripSpec {
                            id: Some(id),
                            depart_s,
                            origin,
                            destination,
                            route: leg.route.clone(),
                        });
                    }
                    if plan_selected || !kept_selected {
                        person_trips = plan_trips;
                    }
                    kept_selected |= plan_selected;
                    plan_active = false;
                }
                "person" => {
                    trips.append(&mut person_trips);
                    person.clear();
                }
                _ => {}
            },
        }
    }
    trips.sort_by(|a, b| a.depart_s.total_cmp(&b.depart_s));
    Ok(trips)
}

/// Writes the run as MATSim events, in time order: departure, link changes
/// and arrival of each agent. Person, vehicle and link ids are agent ids
/// and directed edge ids.
pub fn write_matsim_events<W: Write>(
    trajectories: &[AgentTrajectory],
    mode: &str,
    out: &mut W,
) -> Result<()> {
    let mode = escape(mode);
    // One cursor per agent; step 0 is the departure, step i the entry of
    // edge i, and the step after the last edge the arrival.
    let key = |time: f64| (time.max(0.0) * 1000.0).round() as u64;
    let mut heap: BinaryHeap<Reverse<(u64, u32, u32)>> = trajectories
        .iter()
        .enumerate()
        .filter(|(_, trajectory)| !trajectory.edges.is_empty())
        .map(|(index, trajectory)| Reverse((key(trajectory.depart_s), index as u32, 0u32)))
        .collect();
    writeln!(out, "<?xml version=\"1.0\" encoding=\"utf-8\"?>")?;
    writeln!(out, "<events version=\"1.0\">")?;
    while let Some(Reverse((time_key, index, step))) = heap.pop() {
        let trajectory = &trajectories[index as usize];
        let id = trajectory.agent_id;
        let time = number(time_key as f64 / 1000.0, 3);
        let edges = &trajectory.edges;
        let step = step as usize;
        if step == 0 {
            let link = edges[0];
            writeln!(
                out,
                "\t<event time=\"{time}\" type=\"actend\" person=\"{id}\" link=\"{link}\" actType=\"origin\"/>"
            )?;
            writeln!(
                out,
                "\t<event time=\"{time}\" type=\"departure\" person=\"{id}\" link=\"{link}\" legMode=\"{mode}\"/>"
            )?;
            writeln!(
                out,
                "\t<event time=\"{time}\" type=\"PersonEntersVehicle\" person=\"{id}\" vehicle=\"{id}\"/>"
            )?;
            writeln!(
                out,
                "\t<event time=\"{time}\" type=\"vehicle enters traffic\" person=\"{id}\" link=\"{link}\" vehicle=\"{id}\" networkMode=\"{mode}\" relativePosition=\"1.0\"/>"
            )?;
        } else if step < edges.len() {
            writeln!(
                out,
                "\t<event time=\"{time}\" type=\"left link\" link=\"{}\" vehicle=\"{id}\"/>",
                edges[step - 1]
            )?;
            writeln!(
                out,
                "\t<event time=\"{time}\" type=\"entered link\" link=\"{}\" vehicle=\"{id}\"/>",
                edges[step]
            )?;
        } else {
            let link = edges[edges.len() - 1];
            writeln!(
                out,
                "\t<event time=\"{time}\" type=\"vehicle leaves traffic\" person=\"{id}\" link=\"{link}\" vehicle=\"{id}\" networkMode=\"{mode}\" relativePosition=\"1.0\"/>"
            )?;
            writeln!(
                out,
                "\t<event time=\"{time}\" type=\"PersonLeavesVehicle\" person=\"{id}\" vehicle=\"{id}\"/>"
            )?;
            writeln!(
                out,
                "\t<event time=\"{time}\" type=\"arrival\" person=\"{id}\" link=\"{link}\" legMode=\"{mode}\"/>"
            )?;
            writeln!(
                out,
                "\t<event time=\"{time}\" type=\"actstart\" person=\"{id}\" link=\"{link}\" actType=\"destination\"/>"
            )?;
            continue;
        }
        let next = step + 1;
        let next_time = if next < edges.len() {
            trajectory.enter_s.get(next).map(|time| *time as f64)
        } else {
            trajectory.arrive_s
        };
        if let Some(next_time) = next_time {
            // Times never run backward inside a trip.
            heap.push(Reverse((key(next_time).max(time_key), index, next as u32)));
        }
    }
    writeln!(out, "</events>")?;
    Ok(())
}

/// Trips from MATSim events: the links that each vehicle entered between
/// `vehicle enters traffic` (or `departure`) and `vehicle leaves traffic`
/// (or `arrival`). Link ids must be directed edge ids of the dataset.
pub fn parse_matsim_events<R: BufRead>(reader: R) -> Result<Vec<ObservedTrip>> {
    let mut open: HashMap<String, ObservedTrip> = HashMap::new();
    let mut departures: HashMap<String, f64> = HashMap::new();
    let mut counters: HashMap<String, u32> = HashMap::new();
    let mut trips = Vec::new();
    let parse_link = |text: &str| -> Result<u32> {
        text.parse().map_err(|_| {
            anyhow::anyhow!(
                "link id '{text}' is not a directed edge id; the events must come from a network that NetWeevil exported"
            )
        })
    };
    for (line_index, line) in reader.lines().enumerate() {
        let line = line.with_context(|| format!("reading events line {}", line_index + 1))?;
        if !line.contains("<event ") {
            continue;
        }
        let mut xml = XmlReader::new(&line);
        while let Some(event) = xml.next_event()? {
            let XmlEvent::Start {
                name: "event",
                attrs,
                ..
            } = event
            else {
                continue;
            };
            let time: f64 = attrs.require_parse("time", "event")?;
            let kind = attrs.require("type", "event")?;
            let vehicle = attrs.get("vehicle").or(attrs.get("person"));
            match kind {
                "departure" => {
                    if let Some(person) = attrs.get("person") {
                        departures.insert(person.to_string(), time);
                    }
                }
                "vehicle enters traffic" | "wait2link" => {
                    let Some(vehicle) = vehicle else { continue };
                    let depart_s = attrs
                        .get("person")
                        .and_then(|person| departures.remove(person))
                        .unwrap_or(time);
                    let counter = counters.entry(vehicle.to_string()).or_default();
                    *counter += 1;
                    let id = if *counter > 1 {
                        format!("{vehicle}_{counter}")
                    } else {
                        vehicle.to_string()
                    };
                    let link = parse_link(attrs.require("link", "event")?)?;
                    open.insert(
                        vehicle.to_string(),
                        ObservedTrip {
                            id,
                            depart_s,
                            arrive_s: None,
                            edges: vec![link],
                            enter_s: vec![depart_s],
                        },
                    );
                }
                "entered link" => {
                    let Some(vehicle) = vehicle else { continue };
                    if let Some(trip) = open.get_mut(vehicle) {
                        trip.edges
                            .push(parse_link(attrs.require("link", "event")?)?);
                        trip.enter_s.push(time);
                    }
                }
                "vehicle leaves traffic" => {
                    let Some(vehicle) = vehicle else { continue };
                    if let Some(mut trip) = open.remove(vehicle) {
                        trip.arrive_s = Some(time);
                        trips.push(trip);
                    }
                }
                _ => {}
            }
        }
    }
    // Vehicles that were still under way at the end of the events.
    trips.extend(open.into_values());
    trips.sort_by(|a, b| a.depart_s.total_cmp(&b.depart_s).then(a.id.cmp(&b.id)));
    Ok(trips)
}
