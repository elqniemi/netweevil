//! GTFS fare files to [`TransitFares`]: Fares V1 (`fare_attributes.txt`,
//! `fare_rules.txt`) and the core of Fares V2 (`fare_products.txt`,
//! `fare_leg_rules.txt`, `fare_transfer_rules.txt`, `stop_areas.txt`,
//! `route_networks.txt`, `timeframes.txt`, `rider_categories.txt`).
//!
//! Fare files are optional extras, so a malformed row is dropped and counted
//! in the import diagnostics instead of failing the import.

use std::collections::HashMap;

use anyhow::Result;
use csv::StringRecord;

use crate::fare_model::{
    FARE_NONE, TransitFareAttribute, TransitFareLegRule, TransitFareProduct, TransitFareRule,
    TransitFareTimeframe, TransitFareTransferRule, TransitFares, TransitFaresV1, TransitFaresV2,
    to_milli,
};
use crate::feed::GtfsFeed;
use crate::gtfs::parse_gtfs_time;

/// Assigns dense indexes to ids in first-seen order.
#[derive(Default)]
struct Interner {
    ids: Vec<String>,
    by_id: HashMap<String, u32>,
}

impl Interner {
    fn intern(&mut self, id: &str) -> u32 {
        if let Some(index) = self.by_id.get(id) {
            return *index;
        }
        let index = self.ids.len() as u32;
        self.ids.push(id.to_string());
        self.by_id.insert(id.to_string(), index);
        index
    }

    fn optional(&mut self, id: &str) -> Option<u32> {
        (!id.is_empty()).then(|| self.intern(id))
    }
}

/// A CSV file with its columns addressed by name; missing columns read as
/// empty fields.
struct Table<'a> {
    reader: csv::Reader<&'a [u8]>,
    headers: StringRecord,
}

impl<'a> Table<'a> {
    fn open(raw: &'a str) -> Result<Self> {
        let mut reader = csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(raw.as_bytes());
        let headers = reader.headers()?.clone();
        Ok(Self { reader, headers })
    }

    fn column(&self, name: &str) -> Option<usize> {
        self.headers.iter().position(|header| header.trim() == name)
    }

    fn rows(&mut self) -> impl Iterator<Item = StringRecord> + '_ {
        self.reader.records().filter_map(|record| record.ok())
    }
}

fn field(record: &StringRecord, column: Option<usize>) -> &str {
    column
        .and_then(|index| record.get(index))
        .unwrap_or_default()
        .trim()
}

/// Fare inputs that depend on the rest of the import.
pub(crate) struct FareImportContext<'a> {
    pub(crate) stop_by_id: &'a HashMap<&'a str, u32>,
    pub(crate) route_by_id: &'a HashMap<&'a str, u32>,
    /// Service id to the offsets of its active days in the import window.
    pub(crate) active_services: &'a HashMap<String, Vec<u32>>,
    pub(crate) service_day_offsets_s: &'a [u32],
}

/// `None` when the feed has neither fare files nor agency or zone ids.
pub(crate) fn import_fares(
    feed: &mut GtfsFeed,
    context: &FareImportContext<'_>,
    diagnostics: &mut Vec<String>,
) -> Result<Option<TransitFares>> {
    let stop_count = context.stop_by_id.len();
    let route_count = context.route_by_id.len();
    let mut dropped = 0_usize;

    // Zones, and the platforms of each station for station-level areas.
    let mut zones = Interner::default();
    let mut stop_zone = vec![FARE_NONE; stop_count];
    let mut station_stops = HashMap::<String, Vec<u32>>::new();
    if let Some(raw) = feed.text("stops.txt")? {
        let mut table = Table::open(&raw)?;
        let (id, zone, parent) = (
            table.column("stop_id"),
            table.column("zone_id"),
            table.column("parent_station"),
        );
        for record in table.rows() {
            let Some(&stop) = context.stop_by_id.get(field(&record, id)) else {
                continue;
            };
            if let Some(zone) = zones.optional(field(&record, zone)) {
                stop_zone[stop as usize] = zone;
            }
            let parent = field(&record, parent);
            if !parent.is_empty() {
                station_stops
                    .entry(parent.to_string())
                    .or_default()
                    .push(stop);
            }
        }
    }

    let mut agencies = Interner::default();
    let mut networks = Interner::default();
    let mut route_agency = vec![FARE_NONE; route_count];
    let mut route_network = vec![FARE_NONE; route_count];
    if let Some(raw) = feed.text("routes.txt")? {
        let mut table = Table::open(&raw)?;
        let (id, agency, network) = (
            table.column("route_id"),
            table.column("agency_id"),
            table.column("network_id"),
        );
        for record in table.rows() {
            let Some(&route) = context.route_by_id.get(field(&record, id)) else {
                continue;
            };
            if let Some(agency) = agencies.optional(field(&record, agency)) {
                route_agency[route as usize] = agency;
            }
            if let Some(network) = networks.optional(field(&record, network)) {
                route_network[route as usize] = network;
            }
        }
    }
    if let Some(raw) = feed.text("route_networks.txt")? {
        let mut table = Table::open(&raw)?;
        let (network, route) = (table.column("network_id"), table.column("route_id"));
        for record in table.rows() {
            if let Some(&route) = context.route_by_id.get(field(&record, route))
                && let Some(network) = networks.optional(field(&record, network))
            {
                route_network[route as usize] = network;
            }
        }
    }

    let v1 = match feed.text("fare_attributes.txt")? {
        Some(attributes) => Some(import_v1(
            &attributes,
            feed.text("fare_rules.txt")?.as_deref(),
            context,
            &mut agencies,
            &mut zones,
            &mut dropped,
        )?),
        None => None,
    };
    let v2 = match (
        feed.text("fare_products.txt")?,
        feed.text("fare_leg_rules.txt")?,
    ) {
        (Some(products), Some(leg_rules)) => Some(import_v2(
            feed,
            &products,
            &leg_rules,
            context,
            networks,
            route_network,
            &station_stops,
            &mut dropped,
        )?),
        _ => None,
    };
    if dropped > 0 {
        diagnostics.push(format!(
            "{dropped} fare rows were dropped: unknown reference or unreadable value"
        ));
    }
    if v1.is_none() && v2.is_none() && agencies.ids.is_empty() && zones.ids.is_empty() {
        return Ok(None);
    }
    Ok(Some(TransitFares {
        agencies: agencies.ids,
        route_agency,
        zones: zones.ids,
        stop_zone,
        v1,
        v2,
    }))
}

fn import_v1(
    attributes: &str,
    rules: Option<&str>,
    context: &FareImportContext<'_>,
    agencies: &mut Interner,
    zones: &mut Interner,
    dropped: &mut usize,
) -> Result<TransitFaresV1> {
    let mut fares = Vec::new();
    let mut fare_by_id = HashMap::new();
    let mut table = Table::open(attributes)?;
    let (id, price, currency, payment, transfers, duration, agency) = (
        table.column("fare_id"),
        table.column("price"),
        table.column("currency_type"),
        table.column("payment_method"),
        table.column("transfers"),
        table.column("transfer_duration"),
        table.column("agency_id"),
    );
    for record in table.rows() {
        let fare_id = field(&record, id);
        let Ok(amount) = field(&record, price).parse::<f64>() else {
            *dropped += 1;
            continue;
        };
        if fare_id.is_empty() || !amount.is_finite() || amount < 0.0 {
            *dropped += 1;
            continue;
        }
        fare_by_id.insert(fare_id.to_string(), fares.len() as u32);
        fares.push(TransitFareAttribute {
            fare_id: fare_id.to_string(),
            amount: to_milli(amount),
            currency: field(&record, currency).to_string(),
            payment_method: field(&record, payment).parse().unwrap_or(0),
            transfers: field(&record, transfers).parse().ok(),
            transfer_duration_s: field(&record, duration).parse().ok(),
            agency: agencies.optional(field(&record, agency)),
        });
    }

    let mut parsed = Vec::new();
    if let Some(raw) = rules {
        let mut table = Table::open(raw)?;
        let (id, route, origin, destination, contains) = (
            table.column("fare_id"),
            table.column("route_id"),
            table.column("origin_id"),
            table.column("destination_id"),
            table.column("contains_id"),
        );
        for record in table.rows() {
            let route_id = field(&record, route);
            let route = context.route_by_id.get(route_id).copied();
            let Some(&fare) = fare_by_id.get(field(&record, id)) else {
                *dropped += 1;
                continue;
            };
            if !route_id.is_empty() && route.is_none() {
                // A route outside the import: the rule can never match.
                continue;
            }
            parsed.push(TransitFareRule {
                fare,
                route,
                origin_zone: zones.optional(field(&record, origin)),
                destination_zone: zones.optional(field(&record, destination)),
                contains_zone: zones.optional(field(&record, contains)),
            });
        }
    }
    Ok(TransitFaresV1 {
        fares,
        rules: parsed,
    })
}

#[allow(clippy::too_many_arguments)]
fn import_v2(
    feed: &mut GtfsFeed,
    products_raw: &str,
    leg_rules_raw: &str,
    context: &FareImportContext<'_>,
    mut networks: Interner,
    route_network: Vec<u32>,
    station_stops: &HashMap<String, Vec<u32>>,
    dropped: &mut usize,
) -> Result<TransitFaresV2> {
    let optional_text = |value: &str| (!value.is_empty()).then(|| value.to_string());

    let mut products = Vec::new();
    let mut table = Table::open(products_raw)?;
    let (id, name, amount, currency, media, rider) = (
        table.column("fare_product_id"),
        table.column("fare_product_name"),
        table.column("amount"),
        table.column("currency"),
        table.column("fare_media_id"),
        table.column("rider_category_id"),
    );
    for record in table.rows() {
        let product_id = field(&record, id);
        let Ok(value) = field(&record, amount).parse::<f64>() else {
            *dropped += 1;
            continue;
        };
        if product_id.is_empty() || !value.is_finite() {
            *dropped += 1;
            continue;
        }
        products.push(TransitFareProduct {
            product_id: product_id.to_string(),
            name: field(&record, name).to_string(),
            amount: to_milli(value),
            currency: field(&record, currency).to_string(),
            fare_media_id: optional_text(field(&record, media)),
            rider_category_id: optional_text(field(&record, rider)),
        });
    }

    let mut areas = Interner::default();
    let mut stop_areas = vec![Vec::new(); context.stop_by_id.len()];
    if let Some(raw) = feed.text("stop_areas.txt")? {
        let mut table = Table::open(&raw)?;
        let (area, stop) = (table.column("area_id"), table.column("stop_id"));
        for record in table.rows() {
            let stop_id = field(&record, stop);
            let Some(area) = areas.optional(field(&record, area)) else {
                continue;
            };
            // An area assigned to a station covers its platforms.
            let platforms = context
                .stop_by_id
                .get(stop_id)
                .into_iter()
                .chain(station_stops.get(stop_id).into_iter().flatten());
            for &platform in platforms {
                let list: &mut Vec<u32> = &mut stop_areas[platform as usize];
                if !list.contains(&area) {
                    list.push(area);
                }
            }
        }
    }

    let mut timeframes = Interner::default();
    let mut intervals = Vec::<Vec<(u32, u32)>>::new();
    if let Some(raw) = feed.text("timeframes.txt")? {
        let mut table = Table::open(&raw)?;
        let (group, start, end, service) = (
            table.column("timeframe_group_id"),
            table.column("start_time"),
            table.column("end_time"),
            table.column("service_id"),
        );
        for record in table.rows() {
            let Some(group) = timeframes.optional(field(&record, group)) else {
                continue;
            };
            intervals.resize(timeframes.ids.len(), Vec::new());
            let time = |column, default_s| match field(&record, column) {
                "" => Some(default_s),
                raw => parse_gtfs_time(raw).ok(),
            };
            let (Some(start_s), Some(end_s)) = (time(start, 0), time(end, 24 * 3600)) else {
                *dropped += 1;
                continue;
            };
            for &day in context
                .active_services
                .get(field(&record, service))
                .into_iter()
                .flatten()
            {
                let base = context.service_day_offsets_s[day as usize];
                if end_s > start_s {
                    intervals[group as usize]
                        .push((base.saturating_add(start_s), base.saturating_add(end_s)));
                }
            }
        }
    }

    let mut leg_groups = Interner::default();
    let mut leg_rules = Vec::new();
    let mut table = Table::open(leg_rules_raw)?;
    let has_rule_priority = table.column("rule_priority").is_some();
    let (group, network, from_area, to_area, product, from_timeframe, to_timeframe) = (
        table.column("leg_group_id"),
        table.column("network_id"),
        table.column("from_area_id"),
        table.column("to_area_id"),
        table.column("fare_product_id"),
        table.column("from_timeframe_group_id"),
        table.column("to_timeframe_group_id"),
    );
    let (priority, transfer_only) = (table.column("rule_priority"), table.column("transfer_only"));
    for record in table.rows() {
        let product_id = field(&record, product);
        if product_id.is_empty() {
            *dropped += 1;
            continue;
        }
        leg_rules.push(TransitFareLegRule {
            leg_group: leg_groups.optional(field(&record, group)),
            network: networks.optional(field(&record, network)),
            from_area: areas.optional(field(&record, from_area)),
            to_area: areas.optional(field(&record, to_area)),
            product_id: product_id.to_string(),
            from_timeframe: timeframes.optional(field(&record, from_timeframe)),
            to_timeframe: timeframes.optional(field(&record, to_timeframe)),
            rule_priority: field(&record, priority).parse().ok(),
            transfer_only: field(&record, transfer_only) == "1",
        });
    }
    intervals.resize(timeframes.ids.len(), Vec::new());

    let mut transfer_rules = Vec::new();
    if let Some(raw) = feed.text("fare_transfer_rules.txt")? {
        let mut table = Table::open(&raw)?;
        let (from, to, count, limit, limit_type, transfer_type, product) = (
            table.column("from_leg_group_id"),
            table.column("to_leg_group_id"),
            table.column("transfer_count"),
            table.column("duration_limit"),
            table.column("duration_limit_type"),
            table.column("fare_transfer_type"),
            table.column("fare_product_id"),
        );
        for record in table.rows() {
            let Ok(fare_transfer_type) = field(&record, transfer_type).parse::<u8>() else {
                *dropped += 1;
                continue;
            };
            if fare_transfer_type > 2 {
                *dropped += 1;
                continue;
            }
            transfer_rules.push(TransitFareTransferRule {
                from_leg_group: leg_groups.optional(field(&record, from)),
                to_leg_group: leg_groups.optional(field(&record, to)),
                transfer_count: field(&record, count).parse().ok(),
                duration_limit_s: field(&record, limit).parse().ok(),
                duration_limit_type: field(&record, limit_type).parse().unwrap_or(0),
                fare_transfer_type,
                product_id: optional_text(field(&record, product)),
            });
        }
    }

    let mut default_rider_category = None;
    if let Some(raw) = feed.text("rider_categories.txt")? {
        let mut table = Table::open(&raw)?;
        let (id, is_default) = (
            table.column("rider_category_id"),
            table.column("is_default_fare_category"),
        );
        for record in table.rows() {
            if field(&record, is_default) == "1" {
                default_rider_category = optional_text(field(&record, id));
            }
        }
    }

    Ok(TransitFaresV2 {
        networks: networks.ids,
        route_network,
        areas: areas.ids,
        stop_areas,
        products,
        leg_groups: leg_groups.ids,
        leg_rules,
        transfer_rules,
        timeframes: timeframes
            .ids
            .into_iter()
            .zip(intervals)
            .map(|(timeframe_group_id, intervals)| TransitFareTimeframe {
                timeframe_group_id,
                intervals: merge_intervals(intervals),
            })
            .collect(),
        default_rider_category,
        has_rule_priority,
    })
}

/// Sorted, disjoint intervals covering the same seconds.
fn merge_intervals(mut intervals: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    intervals.sort_unstable();
    let mut merged = Vec::<(u32, u32)>::with_capacity(intervals.len());
    for (start, end) in intervals {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}
