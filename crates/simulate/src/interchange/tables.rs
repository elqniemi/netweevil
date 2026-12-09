//! CSV tables: OD matrices, trips, trajectories and link counts.

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};

use super::xml::number;
use super::{LinkCount, exit_time};
use crate::output::AgentTrajectory;
use crate::scenario::{OdMatrixDemand, OdMatrixEntry, TripSpec};

/// Fields of one CSV line. A field in double quotes can hold commas, and
/// `""` is a quote.
fn split_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(std::mem::take(&mut field)),
            other => field.push(other),
        }
    }
    fields.push(field);
    fields
        .into_iter()
        .map(|field| field.trim().to_string())
        .collect()
}

fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

/// The header and the rows of a CSV text, without empty lines and `#`
/// comments.
struct Table {
    header: Vec<String>,
    rows: Vec<(usize, Vec<String>)>,
}

impl Table {
    fn parse(text: &str, what: &str) -> Result<Self> {
        let mut lines = text
            .lines()
            .enumerate()
            .map(|(index, line)| (index + 1, line.trim_start_matches('\u{feff}')))
            .filter(|(_, line)| !line.trim().is_empty() && !line.trim_start().starts_with('#'));
        let (_, header) = lines
            .next()
            .with_context(|| format!("the {what} CSV is empty"))?;
        let header = split_csv_line(header)
            .into_iter()
            .map(|name| name.to_ascii_lowercase())
            .collect();
        Ok(Self {
            header,
            rows: lines
                .map(|(number, line)| (number, split_csv_line(line)))
                .collect(),
        })
    }

    fn column(&self, names: &[&str]) -> Option<usize> {
        self.header
            .iter()
            .position(|column| names.contains(&column.as_str()))
    }

    fn require(&self, names: &[&str], what: &str) -> Result<usize> {
        self.column(names)
            .with_context(|| format!("the {what} CSV has no '{}' column", names[0]))
    }
}

fn field(row: &[String], column: usize) -> &str {
    row.get(column).map(String::as_str).unwrap_or("")
}

fn parse_number(row: &[String], column: usize, line: usize, name: &str) -> Result<f64> {
    let text = field(row, column);
    text.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .with_context(|| format!("line {line}: {name} '{text}' is not a number"))
}

fn parse_optional(
    row: &[String],
    column: Option<usize>,
    line: usize,
    name: &str,
) -> Result<Option<f64>> {
    match column {
        Some(column) if !field(row, column).is_empty() => {
            parse_number(row, column, line, name).map(Some)
        }
        _ => Ok(None),
    }
}

/// An OD matrix from CSV with the columns `origin,destination,trips` and
/// optionally `start_s,end_s`. Origin and destination are zone ids of the
/// scenario.
pub fn od_matrix_from_csv(text: &str) -> Result<OdMatrixDemand> {
    let table = Table::parse(text, "OD matrix")?;
    let origin = table.require(&["origin", "from", "o"], "OD matrix")?;
    let destination = table.require(&["destination", "to", "d"], "OD matrix")?;
    let trips = table.require(&["trips", "count", "flow"], "OD matrix")?;
    let start = table.column(&["start_s"]);
    let end = table.column(&["end_s"]);
    let mut entries = Vec::with_capacity(table.rows.len());
    for (line, row) in &table.rows {
        let entry = OdMatrixEntry {
            origin: field(row, origin).to_string(),
            destination: field(row, destination).to_string(),
            trips: parse_number(row, trips, *line, "trips")?,
            start_s: parse_optional(row, start, *line, "start_s")?,
            end_s: parse_optional(row, end, *line, "end_s")?,
        };
        if entry.origin.is_empty() || entry.destination.is_empty() {
            bail!("line {line}: origin and destination must not be empty");
        }
        if entry.trips < 0.0 {
            bail!("line {line}: trips must not be negative");
        }
        entries.push(entry);
    }
    Ok(OdMatrixDemand {
        entries,
        scale: 1.0,
    })
}

pub fn od_matrix_to_csv(matrix: &OdMatrixDemand) -> String {
    let mut csv = String::from("origin,destination,trips,start_s,end_s\n");
    let optional = |value: Option<f64>| value.map(|value| number(value, 3)).unwrap_or_default();
    for entry in &matrix.entries {
        let _ = writeln!(
            csv,
            "{},{},{},{},{}",
            csv_field(&entry.origin),
            csv_field(&entry.destination),
            number(entry.trips * matrix.scale, 6),
            optional(entry.start_s),
            optional(entry.end_s),
        );
    }
    csv
}

/// Trips as CSV: `id,depart_s,origin_lon,origin_lat,destination_lon,
/// destination_lat,route`. The route is a list of directed edge ids with
/// spaces between them, or empty.
pub fn trips_to_csv(trips: &[TripSpec]) -> String {
    let mut csv =
        String::from("id,depart_s,origin_lon,origin_lat,destination_lon,destination_lat,route\n");
    for trip in trips {
        let _ = write!(
            csv,
            "{},{},{},{},{},{},",
            csv_field(trip.id.as_deref().unwrap_or("")),
            number(trip.depart_s, 3),
            number(trip.origin[0], 7),
            number(trip.origin[1], 7),
            number(trip.destination[0], 7),
            number(trip.destination[1], 7),
        );
        for (index, edge) in trip.route.iter().enumerate() {
            if index > 0 {
                csv.push(' ');
            }
            let _ = write!(csv, "{edge}");
        }
        csv.push('\n');
    }
    csv
}

pub fn parse_trips_csv(text: &str) -> Result<Vec<TripSpec>> {
    let table = Table::parse(text, "trips")?;
    let id = table.column(&["id", "trip_id", "agent_id"]);
    let depart = table.require(&["depart_s", "depart", "departure_s"], "trips")?;
    let origin_lon = table.require(&["origin_lon", "from_lon"], "trips")?;
    let origin_lat = table.require(&["origin_lat", "from_lat"], "trips")?;
    let destination_lon = table.require(&["destination_lon", "to_lon"], "trips")?;
    let destination_lat = table.require(&["destination_lat", "to_lat"], "trips")?;
    let route = table.column(&["route", "edges"]);
    let mut trips = Vec::with_capacity(table.rows.len());
    for (line, row) in &table.rows {
        let route = match route {
            Some(column) => field(row, column)
                .split_whitespace()
                .map(|edge| {
                    edge.parse::<u32>().ok().with_context(|| {
                        format!("line {line}: route edge '{edge}' is not an edge id")
                    })
                })
                .collect::<Result<Vec<u32>>>()?,
            None => Vec::new(),
        };
        trips.push(TripSpec {
            id: id
                .map(|column| field(row, column))
                .filter(|id| !id.is_empty())
                .map(str::to_string),
            depart_s: parse_number(row, depart, *line, "depart_s")?,
            origin: [
                parse_number(row, origin_lon, *line, "origin_lon")?,
                parse_number(row, origin_lat, *line, "origin_lat")?,
            ],
            destination: [
                parse_number(row, destination_lon, *line, "destination_lon")?,
                parse_number(row, destination_lat, *line, "destination_lat")?,
            ],
            route,
        });
    }
    Ok(trips)
}

/// One row per agent and edge: `agent_id,fleet_id,seq,edge_id,enter_s,
/// exit_s`. `exit_s` is empty for the edge on which an unfinished agent
/// stood at the end of the run.
pub fn trajectories_to_csv(trajectories: &[AgentTrajectory]) -> String {
    let mut csv = String::from("agent_id,fleet_id,seq,edge_id,enter_s,exit_s\n");
    for trajectory in trajectories {
        let fleet = csv_field(&trajectory.fleet_id);
        for (index, edge) in trajectory.edges.iter().enumerate() {
            let Some(enter) = trajectory.enter_s.get(index) else {
                break;
            };
            let exit = exit_time(trajectory, index)
                .map(|time| number(time, 2))
                .unwrap_or_default();
            let _ = writeln!(
                csv,
                "{},{fleet},{index},{edge},{},{exit}",
                trajectory.agent_id,
                number(*enter as f64, 2),
            );
        }
    }
    csv
}

/// Link counts as CSV: `edge_id,start_s,end_s,count`.
pub fn link_counts_to_csv(counts: &[LinkCount]) -> String {
    let mut csv = String::from("edge_id,start_s,end_s,count\n");
    for count in counts {
        let _ = writeln!(
            csv,
            "{},{},{},{}",
            count.edge,
            number(count.start_s, 2),
            number(count.end_s, 2),
            number(count.count, 3),
        );
    }
    csv
}

/// Link counts from CSV with the columns `edge_id,count` and optionally
/// `start_s,end_s`. A row without a period covers the whole run.
pub fn parse_link_counts_csv(text: &str) -> Result<Vec<LinkCount>> {
    let table = Table::parse(text, "counts")?;
    let edge = table.require(&["edge_id", "edge", "link_id"], "counts")?;
    let count = table.require(&["count", "vehicles", "volume"], "counts")?;
    let start = table.column(&["start_s"]);
    let end = table.column(&["end_s"]);
    let mut counts = Vec::with_capacity(table.rows.len());
    for (line, row) in &table.rows {
        let text = field(row, edge);
        counts.push(LinkCount {
            edge: text
                .parse()
                .ok()
                .with_context(|| format!("line {line}: edge_id '{text}' is not an edge id"))?,
            start_s: parse_optional(row, start, *line, "start_s")?.unwrap_or(0.0),
            end_s: parse_optional(row, end, *line, "end_s")?.unwrap_or(f64::INFINITY),
            count: parse_number(row, count, *line, "count")?,
        });
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn od_matrix_round_trips() {
        let text = "origin,destination,trips,start_s,end_s\n\"north, a\",centre,120.5,25200,28800\ncentre,north,40,,\n";
        let matrix = od_matrix_from_csv(text).unwrap();
        assert_eq!(matrix.entries.len(), 2);
        assert_eq!(matrix.entries[0].origin, "north, a");
        assert_eq!(matrix.entries[0].start_s, Some(25200.0));
        assert_eq!(matrix.entries[1].end_s, None);
        assert_eq!(
            od_matrix_from_csv(&od_matrix_to_csv(&matrix)).unwrap(),
            matrix
        );
        assert!(od_matrix_from_csv("origin,destination\na,b\n").is_err());
    }

    #[test]
    fn trips_and_counts_round_trip() {
        let trips = vec![
            TripSpec {
                id: Some("a".to_string()),
                depart_s: 10.5,
                origin: [6.5, 53.2],
                destination: [6.6, 53.25],
                route: vec![3, 9, 12],
            },
            TripSpec {
                id: None,
                depart_s: 20.0,
                origin: [6.51, 53.21],
                destination: [6.61, 53.26],
                route: Vec::new(),
            },
        ];
        assert_eq!(parse_trips_csv(&trips_to_csv(&trips)).unwrap(), trips);
        let counts = vec![LinkCount {
            edge: 7,
            start_s: 0.0,
            end_s: 900.0,
            count: 42.0,
        }];
        assert_eq!(
            parse_link_counts_csv(&link_counts_to_csv(&counts)).unwrap(),
            counts
        );
        let whole = parse_link_counts_csv("edge_id,count\n7,10\n").unwrap();
        assert!(whole[0].end_s.is_infinite());
    }
}
