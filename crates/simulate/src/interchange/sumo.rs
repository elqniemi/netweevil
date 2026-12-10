//! SUMO files: plain node and edge files for `netconvert`, routes and
//! trips, edge data (`meandata`) and floating car data.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use anyhow::{Context, Result, bail};

use super::xml::{Attrs, XmlEvent, XmlReader, escape, number, parse_time};
use super::{LinkCount, exit_time, usable_edges};
use crate::control::Frame;
use crate::network::SimNetwork;
use crate::output::AgentTrajectory;
use crate::scenario::TripSpec;

/// The nodes of one fleet's network as a SUMO plain node file, with
/// longitude and latitude as x and y. `netconvert` takes it with
/// `--proj.utm`.
pub fn sumo_nodes_xml(network: &SimNetwork, speed_table: usize) -> String {
    let mut used = vec![false; network.node_count()];
    let mut signal = vec![false; network.node_count()];
    for edge in usable_edges(network, speed_table) {
        used[network.edge_from[edge] as usize] = true;
        used[network.edge_to[edge] as usize] = true;
        if network.edge_signal[edge] {
            signal[network.edge_to[edge] as usize] = true;
        }
    }
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<nodes>\n");
    for node in (0..network.node_count()).filter(|node| used[*node]) {
        let kind = if signal[node] {
            "traffic_light"
        } else {
            "priority"
        };
        let _ = writeln!(
            xml,
            "\t<node id=\"{node}\" x=\"{}\" y=\"{}\" type=\"{kind}\"/>",
            number(network.node_lon[node], 7),
            number(network.node_lat[node], 7),
        );
    }
    xml.push_str("</nodes>\n");
    xml
}

/// The edges of one fleet's network as a SUMO plain edge file. An edge id
/// is a directed edge id of the dataset.
pub fn sumo_edges_xml(network: &SimNetwork, speed_table: usize) -> String {
    let speeds = &network.fleet_freeflow_mps[speed_table];
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<edges>\n");
    for edge in usable_edges(network, speed_table) {
        let length = network.edge_length_m[edge].max(0.1) as f64;
        let lanes = (network.edge_storage_pcu[edge] as f64 * 7.5 / length)
            .round()
            .max(1.0);
        // An edge with a polyline carries it as its shape, in the
        // coordinates of the node file.
        let line = network.edge_polyline(edge);
        let shape = if line.len() > 2 {
            let points = line
                .iter()
                .map(|point| format!("{},{}", number(point[0], 7), number(point[1], 7)))
                .collect::<Vec<_>>();
            format!(" shape=\"{}\"", points.join(" "))
        } else {
            String::new()
        };
        let _ = writeln!(
            xml,
            "\t<edge id=\"{edge}\" from=\"{}\" to=\"{}\" numLanes=\"{}\" speed=\"{}\" length=\"{}\"{shape}/>",
            network.edge_from[edge],
            network.edge_to[edge],
            lanes as u32,
            number(speeds[edge] as f64, 3),
            number(length, 2),
        );
    }
    xml.push_str("</edges>\n");
    xml
}

/// The run as SUMO routes: one vehicle per agent with the edges it drove,
/// by rising departure time.
pub fn sumo_routes_xml(trajectories: &[AgentTrajectory]) -> String {
    let mut order: Vec<&AgentTrajectory> = trajectories
        .iter()
        .filter(|trajectory| !trajectory.edges.is_empty())
        .collect();
    order.sort_by(|a, b| {
        a.depart_s
            .total_cmp(&b.depart_s)
            .then(a.agent_id.cmp(&b.agent_id))
    });
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<routes>\n");
    let mut types: Vec<&str> = order
        .iter()
        .map(|trajectory| trajectory.fleet_id.as_str())
        .collect();
    types.sort_unstable();
    types.dedup();
    for fleet in types {
        let _ = writeln!(
            xml,
            "\t<vType id=\"{}\" vClass=\"passenger\"/>",
            escape(fleet)
        );
    }
    for trajectory in order {
        let _ = write!(
            xml,
            "\t<vehicle id=\"{}\" type=\"{}\" depart=\"{}\">\n\t\t<route edges=\"",
            trajectory.agent_id,
            escape(&trajectory.fleet_id),
            number(trajectory.depart_s, 2),
        );
        for (index, edge) in trajectory.edges.iter().enumerate() {
            if index > 0 {
                xml.push(' ');
            }
            let _ = write!(xml, "{edge}");
        }
        xml.push_str("\"/>\n\t</vehicle>\n");
    }
    xml.push_str("</routes>\n");
    xml
}

/// Trips as a SUMO trip file, by rising departure time. A trip with a
/// route names its first and last edge. A trip without one names its
/// endpoints as `fromLonLat` and `toLonLat`.
pub fn sumo_trips_xml(trips: &[TripSpec]) -> String {
    let mut order: Vec<(usize, &TripSpec)> = trips.iter().enumerate().collect();
    order.sort_by(|a, b| a.1.depart_s.total_cmp(&b.1.depart_s).then(a.0.cmp(&b.0)));
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<routes>\n");
    for (index, trip) in order {
        let id = trip.id.clone().unwrap_or_else(|| format!("trip_{index}"));
        let _ = write!(
            xml,
            "\t<trip id=\"{}\" depart=\"{}\"",
            escape(&id),
            number(trip.depart_s, 2)
        );
        match (trip.route.first(), trip.route.last()) {
            (Some(first), Some(last)) => {
                let _ = write!(xml, " from=\"{first}\" to=\"{last}\"");
            }
            _ => {
                let _ = write!(
                    xml,
                    " fromLonLat=\"{},{}\" toLonLat=\"{},{}\"",
                    number(trip.origin[0], 7),
                    number(trip.origin[1], 7),
                    number(trip.destination[0], 7),
                    number(trip.destination[1], 7),
                );
            }
        }
        xml.push_str("/>\n");
    }
    xml.push_str("</routes>\n");
    xml
}

fn parse_edges(text: &str, element: &str) -> Result<Vec<u32>> {
    text.split_whitespace()
        .map(|id| {
            id.parse::<u32>().map_err(|_| {
                anyhow::anyhow!(
                    "<{element}> edge id '{id}' is not a directed edge id; the file must use a network that NetWeevil exported"
                )
            })
        })
        .collect()
}

fn parse_lon_lat(text: &str, element: &str) -> Result<[f64; 2]> {
    let mut parts = text.split(',').map(|part| part.trim().parse::<f64>());
    match (parts.next(), parts.next()) {
        (Some(Ok(lon)), Some(Ok(lat))) => Ok([lon, lat]),
        _ => bail!("<{element}> has a malformed lon,lat pair '{text}'"),
    }
}

/// Trips from a SUMO route or trip file: `vehicle` with a route, `trip`
/// with `from`/`to` edges or `fromLonLat`/`toLonLat`, and `flow` with a
/// number, rate or period. Edge ids must be directed edge ids of the
/// dataset. A vehicle keeps its route. A trip or flow between two edges
/// runs between the midpoints of the edges and gets a new route.
pub fn parse_sumo_demand(xml: &str, network: &SimNetwork) -> Result<Vec<TripSpec>> {
    let edge_count = network.edge_count() as u32;
    let midpoint = |edge: u32, element: &str| -> Result<[f64; 2]> {
        if edge >= edge_count {
            bail!("<{element}> edge {edge} is not in the dataset");
        }
        let (lon, lat) = network.edge_midpoint(edge as usize);
        Ok([lon, lat])
    };
    let endpoints = |attrs: &Attrs<'_>, element: &str| -> Result<([f64; 2], [f64; 2])> {
        let origin = match (attrs.get("fromLonLat"), attrs.get("from")) {
            (Some(text), _) => parse_lon_lat(text, element)?,
            (None, Some(edge)) => midpoint(
                parse_edges(edge, element)?
                    .first()
                    .copied()
                    .with_context(|| format!("<{element}> has an empty 'from'"))?,
                element,
            )?,
            (None, None) => bail!("<{element}> needs 'from' or 'fromLonLat'"),
        };
        let destination = match (attrs.get("toLonLat"), attrs.get("to")) {
            (Some(text), _) => parse_lon_lat(text, element)?,
            (None, Some(edge)) => midpoint(
                parse_edges(edge, element)?
                    .first()
                    .copied()
                    .with_context(|| format!("<{element}> has an empty 'to'"))?,
                element,
            )?,
            (None, None) => bail!("<{element}> needs 'to' or 'toLonLat'"),
        };
        Ok((origin, destination))
    };
    let routed = |id: &str, depart_s: f64, route: &[u32]| -> Result<TripSpec> {
        let (Some(first), Some(last)) = (route.first(), route.last()) else {
            bail!("vehicle '{id}' has an empty route");
        };
        let (from_lon, from_lat) = {
            let from = midpoint(*first, "route")?;
            (from[0], from[1])
        };
        let to = midpoint(*last, "route")?;
        Ok(TripSpec {
            id: Some(id.to_string()),
            depart_s,
            origin: [from_lon, from_lat],
            destination: to,
            route: route.to_vec(),
        })
    };
    let depart = |attrs: &Attrs<'_>, key: &str, element: &str| -> Result<f64> {
        let text = attrs.require(key, element)?;
        parse_time(text).with_context(|| {
            format!(
                "<{element}> {key}=\"{text}\" is not a time; triggered departures are not supported"
            )
        })
    };

    let mut reader = XmlReader::new(xml);
    let mut named_routes: HashMap<String, Vec<u32>> = HashMap::new();
    let mut trips = Vec::new();
    // The vehicle or flow whose child <route> is still to come.
    let mut pending: Option<(String, Vec<f64>)> = None;
    while let Some(event) = reader.next_event()? {
        match event {
            XmlEvent::Start { name, attrs, empty } => match name {
                "route" => {
                    let edges = parse_edges(attrs.require("edges", "route")?, "route")?;
                    if let Some((id, departures)) = pending.as_ref() {
                        for (index, depart_s) in departures.iter().enumerate() {
                            let trip_id = if departures.len() > 1 {
                                format!("{id}.{index}")
                            } else {
                                id.clone()
                            };
                            trips.push(routed(&trip_id, *depart_s, &edges)?);
                        }
                        pending = None;
                    } else if let Some(id) = attrs.get("id") {
                        named_routes.insert(id.to_string(), edges);
                    }
                }
                "vehicle" => {
                    let id = attrs.require("id", "vehicle")?.to_string();
                    let depart_s = depart(&attrs, "depart", "vehicle")?;
                    match attrs.get("route") {
                        Some(route_id) => {
                            let edges = named_routes.get(route_id).with_context(|| {
                                format!("vehicle '{id}' uses the unknown route '{route_id}'")
                            })?;
                            trips.push(routed(&id, depart_s, edges)?);
                        }
                        None if empty => bail!("vehicle '{id}' has no route"),
                        None => pending = Some((id, vec![depart_s])),
                    }
                }
                "trip" => {
                    let (origin, destination) = endpoints(&attrs, "trip")?;
                    trips.push(TripSpec {
                        id: Some(attrs.require("id", "trip")?.to_string()),
                        depart_s: depart(&attrs, "depart", "trip")?,
                        origin,
                        destination,
                        route: Vec::new(),
                    });
                }
                "flow" => {
                    let id = attrs.require("id", "flow")?.to_string();
                    let begin = depart(&attrs, "begin", "flow")?;
                    let end = match attrs.get("end") {
                        Some(_) => depart(&attrs, "end", "flow")?,
                        None => begin + 3600.0,
                    };
                    let span = (end - begin).max(0.0);
                    let count = if let Some(number) = attrs.parse::<f64>("number", "flow")? {
                        number
                    } else if let Some(rate) = attrs.parse::<f64>("vehsPerHour", "flow")? {
                        rate * span / 3600.0
                    } else if let Some(period) = attrs.parse::<f64>("period", "flow")? {
                        if period > 0.0 { span / period } else { 0.0 }
                    } else if let Some(probability) = attrs.parse::<f64>("probability", "flow")? {
                        probability * span
                    } else {
                        bail!("flow '{id}' needs number, vehsPerHour, period or probability");
                    };
                    let count = count.round().max(0.0) as usize;
                    let departures: Vec<f64> = (0..count)
                        .map(|index| begin + span * index as f64 / count.max(1) as f64)
                        .collect();
                    if let Some(route_id) = attrs.get("route") {
                        let edges = named_routes.get(route_id).with_context(|| {
                            format!("flow '{id}' uses the unknown route '{route_id}'")
                        })?;
                        for (index, depart_s) in departures.iter().enumerate() {
                            trips.push(routed(&format!("{id}.{index}"), *depart_s, edges)?);
                        }
                    } else if attrs.get("from").is_some() || attrs.get("fromLonLat").is_some() {
                        let (origin, destination) = endpoints(&attrs, "flow")?;
                        for (index, depart_s) in departures.iter().enumerate() {
                            trips.push(TripSpec {
                                id: Some(format!("{id}.{index}")),
                                depart_s: *depart_s,
                                origin,
                                destination,
                                route: Vec::new(),
                            });
                        }
                    } else if !empty {
                        pending = Some((id, departures));
                    } else {
                        bail!("flow '{id}' has no route and no from/to");
                    }
                }
                _ => {}
            },
            XmlEvent::End { name } => {
                if (name == "vehicle" || name == "flow")
                    && let Some((id, _)) = pending.take()
                {
                    bail!("{name} '{id}' has no route");
                }
            }
            XmlEvent::Text(_) => {}
        }
    }
    trips.sort_by(|a, b| a.depart_s.total_cmp(&b.depart_s));
    Ok(trips)
}

/// The run as SUMO edge data: per period and edge the vehicles that
/// entered, departed on and left the edge, the mean travel time and speed,
/// and the density.
pub fn sumo_edge_data_xml(
    trajectories: &[AgentTrajectory],
    network: &SimNetwork,
    interval_s: f64,
) -> String {
    #[derive(Default)]
    struct Cell {
        entered: u32,
        departed: u32,
        left: u32,
        arrived: u32,
        travel_s: f64,
        sampled_s: f64,
    }
    let interval_s = if interval_s > 0.0 { interval_s } else { 900.0 };
    let bin = |time: f64| (time.max(0.0) / interval_s).floor() as u64;
    let mut cells: BTreeMap<(u64, u32), Cell> = BTreeMap::new();
    for trajectory in trajectories {
        let last = trajectory.edges.len().saturating_sub(1);
        for (index, edge) in trajectory.edges.iter().enumerate() {
            let Some(enter) = trajectory.enter_s.get(index).map(|time| *time as f64) else {
                break;
            };
            let cell = cells.entry((bin(enter), *edge)).or_default();
            if index == 0 {
                cell.departed += 1;
            } else {
                cell.entered += 1;
            }
            let Some(exit) = exit_time(trajectory, index) else {
                continue;
            };
            let cell = cells.entry((bin(exit), *edge)).or_default();
            if index == last {
                cell.arrived += 1;
            } else {
                cell.left += 1;
            }
            cell.travel_s += (exit - enter).max(0.0);
            cell.sampled_s += (exit - enter).max(0.0);
        }
    }
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<meandata>\n");
    let mut current: Option<u64> = None;
    for ((bin, edge), cell) in &cells {
        if current != Some(*bin) {
            if current.is_some() {
                xml.push_str("\t</interval>\n");
            }
            current = Some(*bin);
            let _ = writeln!(
                xml,
                "\t<interval begin=\"{}\" end=\"{}\" id=\"netweevil\">",
                number(*bin as f64 * interval_s, 2),
                number((*bin + 1) as f64 * interval_s, 2)
            );
        }
        let _ = write!(
            xml,
            "\t\t<edge id=\"{edge}\" sampledSeconds=\"{}\" entered=\"{}\" departed=\"{}\" left=\"{}\" arrived=\"{}\"",
            number(cell.sampled_s, 2),
            cell.entered,
            cell.departed,
            cell.left,
            cell.arrived,
        );
        let done = cell.left + cell.arrived;
        if done > 0 {
            let length = network
                .edge_length_m
                .get(*edge as usize)
                .copied()
                .unwrap_or(0.0) as f64;
            let travel_time = cell.travel_s / done as f64;
            let _ = write!(xml, " traveltime=\"{}\"", number(travel_time, 2));
            if travel_time > 0.0 && length > 0.0 {
                let _ = write!(
                    xml,
                    " speed=\"{}\" density=\"{}\"",
                    number(length / travel_time, 2),
                    number(cell.sampled_s / interval_s / (length / 1000.0), 2),
                );
            }
        }
        xml.push_str("/>\n");
    }
    if current.is_some() {
        xml.push_str("\t</interval>\n");
    }
    xml.push_str("</meandata>\n");
    xml
}

/// Counts from SUMO edge data: `entered` plus `departed` of each edge and
/// interval. Edge ids must be directed edge ids of the dataset.
pub fn parse_sumo_edge_data(xml: &str) -> Result<Vec<LinkCount>> {
    let mut reader = XmlReader::new(xml);
    let mut period: Option<(f64, f64)> = None;
    let mut counts = Vec::new();
    while let Some(event) = reader.next_event()? {
        match event {
            XmlEvent::Start { name, attrs, .. } => match name {
                "interval" => {
                    period = Some((
                        attrs.require_parse("begin", "interval")?,
                        attrs.require_parse("end", "interval")?,
                    ));
                }
                "edge" => {
                    let (start_s, end_s) = period.context("<edge> outside an <interval>")?;
                    let edge = parse_edges(attrs.require("id", "edge")?, "edge")?
                        .first()
                        .copied()
                        .context("<edge> has an empty id")?;
                    let entered: Option<f64> = attrs.parse("entered", "edge")?;
                    let departed: Option<f64> = attrs.parse("departed", "edge")?;
                    let count = match (entered, departed) {
                        (None, None) => attrs
                            .parse::<f64>("left", "edge")?
                            .context("<edge> has no 'entered' and no 'left' attribute")?,
                        (entered, departed) => entered.unwrap_or(0.0) + departed.unwrap_or(0.0),
                    };
                    counts.push(LinkCount {
                        edge,
                        start_s,
                        end_s,
                        count,
                    });
                }
                _ => {}
            },
            XmlEvent::End { name } => {
                if name == "interval" {
                    period = None;
                }
            }
            XmlEvent::Text(_) => {}
        }
    }
    Ok(counts)
}

/// The frames of a run as SUMO floating car data with geographic
/// coordinates (as `--fcd-output.geo` writes them).
pub fn sumo_fcd_xml<'a>(frames: impl Iterator<Item = &'a Frame>, network: &SimNetwork) -> String {
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<fcd-export>\n");
    for frame in frames {
        let _ = writeln!(xml, "\t<timestep time=\"{}\">", number(frame.t, 2));
        for index in 0..frame.agent_id.len() {
            let edge = frame.edge[index];
            if edge as usize >= network.edge_count() {
                continue;
            }
            let fraction = frame.fraction[index] as f64;
            let (lon, lat) = network.position_on_edge(edge, fraction);
            let _ = writeln!(
                xml,
                "\t\t<vehicle id=\"{}\" x=\"{}\" y=\"{}\" angle=\"{}\" speed=\"{}\" pos=\"{}\" lane=\"{edge}_0\"/>",
                frame.agent_id[index],
                number(lon, 7),
                number(lat, 7),
                number(network.edge_heading_at(edge, fraction), 1),
                number(frame.speed_mps[index] as f64, 2),
                number(fraction * network.edge_length_m[edge as usize] as f64, 2),
            );
        }
        xml.push_str("\t</timestep>\n");
    }
    xml.push_str("</fcd-export>\n");
    xml
}
