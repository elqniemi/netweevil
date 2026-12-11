//! Fare import, journey pricing per rule type, and the cost-aware search
//! against an exhaustive enumeration.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::fixtures::*;
use crate::fare_engine::{FareEngine, Ride};
use crate::fare_model::to_milli;
use crate::legs::{haversine_m, seconds_for_distance};
use crate::runtime::build_departures_by_stop;
use crate::*;

/// Stops A, B (zone Z1), C (Z2), D (Z3) ~670 m apart. A bus (route BUS, 30
/// minutes A to D) and an express train (route RAIL, 10 minutes A to D).
fn fare_feed() -> GtfsFiles {
    let mut files = feed(
        &[],
        &[],
        &["BUS,WEEK,B1,D", "RAIL,WEEK,X1,D", "BUS,WEEK,B2,D"],
        &[
            "X1,08:05:00,08:05:00,A,1",
            "X1,08:15:00,08:15:00,D,2",
            "B1,08:10:00,08:10:00,A,1",
            "B1,08:20:00,08:20:00,B,2",
            "B1,08:30:00,08:30:00,C,3",
            "B1,08:40:00,08:40:00,D,4",
            "B2,09:10:00,09:10:00,A,1",
            "B2,09:20:00,09:20:00,B,2",
            "B2,09:30:00,09:30:00,C,3",
            "B2,09:40:00,09:40:00,D,4",
        ],
    );
    files.insert(
        "stops.txt",
        csv(
            "stop_id,stop_name,stop_lat,stop_lon,zone_id",
            &[
                "A,A,53.0,6.0,Z1",
                "B,B,53.0,6.01,Z1",
                "C,C,53.0,6.02,Z2",
                "D,D,53.0,6.03,Z3",
            ],
        ),
    );
    files.insert(
        "routes.txt",
        csv(
            "route_id,agency_id,route_short_name,route_long_name,route_type,network_id",
            &["BUS,A,1,Bus,3,city", "RAIL,A,X,Express,2,rail"],
        ),
    );
    files
}

fn with_v1(mut files: GtfsFiles, attributes: &[&str], rules: &[&str]) -> GtfsFiles {
    files.insert(
        "fare_attributes.txt",
        csv(
            "fare_id,price,currency_type,payment_method,transfers,transfer_duration",
            attributes,
        ),
    );
    files.insert(
        "fare_rules.txt",
        csv(
            "fare_id,route_id,origin_id,destination_id,contains_id",
            rules,
        ),
    );
    files
}

fn with_v2(
    mut files: GtfsFiles,
    products: &[&str],
    leg_rules: &[&str],
    transfer_rules: &[&str],
) -> GtfsFiles {
    files.insert(
        "fare_products.txt",
        csv(
            "fare_product_id,fare_product_name,amount,currency,fare_media_id",
            products,
        ),
    );
    files.insert(
        "fare_leg_rules.txt",
        csv(
            "leg_group_id,network_id,from_area_id,to_area_id,fare_product_id",
            leg_rules,
        ),
    );
    files.insert(
        "fare_transfer_rules.txt",
        csv(
            "from_leg_group_id,to_leg_group_id,transfer_count,duration_limit,duration_limit_type,fare_transfer_type,fare_product_id",
            transfer_rules,
        ),
    );
    files.insert(
        "stop_areas.txt",
        csv(
            "area_id,stop_id",
            &["inner,A", "inner,B", "inner,C", "outer,D"],
        ),
    );
    files
}

fn options(source: TransitFareSource) -> TransitFareOptions {
    TransitFareOptions {
        source,
        ..TransitFareOptions::default()
    }
}

fn custom(model: TransitFareModel) -> TransitFareOptions {
    TransitFareOptions {
        model: Some(model),
        ..TransitFareOptions::default()
    }
}

fn eur(boarding_fare: f64) -> TransitFareModel {
    TransitFareModel {
        currency: "EUR".to_string(),
        boarding_fare,
        ..TransitFareModel::default()
    }
}

/// A ride between two stops of the fare feed, passing the stops between.
fn ride(
    bundle: &TransitBundle,
    engine: &FareEngine,
    route: &str,
    stops: &[&str],
    departure_s: u32,
    arrival_s: u32,
) -> Ride {
    let stop = |stop_id: &str| {
        bundle
            .stops
            .iter()
            .position(|stop| stop.stop_id == stop_id)
            .expect("stop") as u32
    };
    let indexes = stops.iter().map(|id| stop(id)).collect::<Vec<_>>();
    Ride {
        route: bundle
            .routes
            .iter()
            .position(|known| known.route_id == route)
            .expect("route") as u32,
        board_stop: indexes[0],
        alight_stop: *indexes.last().unwrap(),
        departure_s,
        arrival_s,
        zones: indexes
            .iter()
            .fold(0, |zones, stop| zones | engine.stop_zone_bit(*stop)),
        distance_m: indexes
            .windows(2)
            .map(|pair| {
                let (a, b) = (
                    &bundle.stops[pair[0] as usize],
                    &bundle.stops[pair[1] as usize],
                );
                haversine_m(a.lon, a.lat, b.lon, b.lat)
            })
            .sum(),
    }
}

/// Price in thousandths of the rides `(route, stops, departure, arrival)`.
fn price(
    bundle: &TransitBundle,
    options: &TransitFareOptions,
    rides: &[(&str, &[&str], u32, u32)],
) -> i64 {
    let engine = FareEngine::compile(bundle, options).expect("fare rules compile");
    let rides = rides
        .iter()
        .map(|(route, stops, departure_s, arrival_s)| {
            ride(bundle, &engine, route, stops, *departure_s, *arrival_s)
        })
        .collect::<Vec<_>>();
    engine.capped(engine.price_rides(&rides).0)
}

#[test]
fn v1_fares_match_routes_and_zone_pairs() {
    let bundle = import(
        with_v1(
            fare_feed(),
            &[
                "BUS12,2.00,EUR,0,0,",
                "BUS13,3.50,EUR,0,0,",
                "ANY,9.00,EUR,0,0,",
                "RAIL,5.00,EUR,1,0,",
            ],
            &[
                "BUS12,BUS,Z1,Z2,",
                "BUS13,BUS,Z1,Z3,",
                "ANY,BUS,,,",
                "RAIL,RAIL,,,",
            ],
        ),
        1,
    );
    let v1 = options(TransitFareSource::GtfsV1);
    assert_eq!(price(&bundle, &v1, &[("BUS", &["A", "C"], 0, 600)]), 2000);
    assert_eq!(price(&bundle, &v1, &[("BUS", &["A", "D"], 0, 600)]), 3500);
    // No zone-pair row for Z2 -> Z3: the fare without zones applies.
    assert_eq!(price(&bundle, &v1, &[("BUS", &["C", "D"], 0, 600)]), 9000);
    assert_eq!(price(&bundle, &v1, &[("RAIL", &["A", "D"], 0, 600)]), 5000);
    // `transfers = 0`: every ride pays again.
    assert_eq!(
        price(
            &bundle,
            &v1,
            &[
                ("BUS", &["A", "C"], 0, 600),
                ("RAIL", &["C", "D"], 700, 900)
            ]
        ),
        7000
    );
}

#[test]
fn v1_transfers_respect_count_and_duration() {
    let feed = |transfers: &str| {
        import(
            with_v1(
                fare_feed(),
                &[&format!("FLAT,2.00,EUR,0,{transfers},3600")],
                &[],
            ),
            1,
        )
    };
    let v1 = options(TransitFareSource::GtfsV1);
    let three = |second_s: u32, third_s: u32| -> Vec<(&str, &[&str], u32, u32)> {
        vec![
            ("BUS", &["A", "B"], 0, 300),
            ("RAIL", &["B", "C"], second_s, second_s + 300),
            ("BUS", &["C", "D"], third_s, third_s + 300),
        ]
    };
    // Unlimited transfers inside the hour: one ticket.
    assert_eq!(price(&feed(""), &v1, &three(1200, 2400)), 2000);
    // The third boarding is after the hour: a second ticket.
    assert_eq!(price(&feed(""), &v1, &three(1200, 3601)), 4000);
    // The limit runs from the first boarding, not the latest.
    assert_eq!(price(&feed(""), &v1, &three(3000, 3700)), 4000);
    // One transfer permitted: the third ride needs a new ticket.
    assert_eq!(price(&feed("1"), &v1, &three(1200, 2400)), 4000);
    assert_eq!(price(&feed("0"), &v1, &three(1200, 2400)), 6000);
}

#[test]
fn v1_zone_tickets_reprice_when_a_transfer_extends_them() {
    // A ticket is priced from where it was first used to where it is last
    // used, so a transfer onto a second ride costs the difference.
    let bundle = import(
        with_v1(
            fare_feed(),
            &[
                "Z11,1.00,EUR,0,,3600",
                "Z12,2.00,EUR,0,,3600",
                "Z13,2.50,EUR,0,,3600",
                "Z23,1.50,EUR,0,,3600",
            ],
            &["Z11,,Z1,Z1,", "Z12,,Z1,Z2,", "Z13,,Z1,Z3,", "Z23,,Z2,Z3,"],
        ),
        1,
    );
    let v1 = options(TransitFareSource::GtfsV1);
    let rides: [(&str, &[&str], u32, u32); 2] = [
        ("BUS", &["A", "C"], 0, 600),
        ("RAIL", &["C", "D"], 900, 1200),
    ];
    // Z1 -> Z3 on one ticket (2.50) beats Z1 -> Z2 plus Z2 -> Z3 (3.50).
    assert_eq!(price(&bundle, &v1, &rides), 2500);
    let router = router(bundle);
    let mut request = depart_at(hm(8, 0));
    request.fares = Some(v1);
    request.destination = point("dest", 6.03);
    let fare = router
        .execute_route(&request)
        .unwrap()
        .summary
        .fare
        .unwrap();
    assert_eq!((fare.fare, fare.currency.as_str()), (2.5, "EUR"));
    assert_eq!(fare.components.len(), 1);
    assert_eq!(fare.components[0].fare_id.as_deref(), Some("Z13"));
}

#[test]
fn v1_contains_rules_name_the_zones_passed_through() {
    let bundle = import(
        with_v1(
            fare_feed(),
            &[
                "ONE,1.00,EUR,0,,3600",
                "TWO,1.80,EUR,0,,3600",
                "ALL,2.40,EUR,0,,3600",
            ],
            &[
                "ONE,,,,Z1",
                "TWO,,,,Z1",
                "TWO,,,,Z2",
                "ALL,,,,Z1",
                "ALL,,,,Z2",
                "ALL,,,,Z3",
            ],
        ),
        1,
    );
    let v1 = options(TransitFareSource::GtfsV1);
    assert_eq!(price(&bundle, &v1, &[("BUS", &["A", "B"], 0, 600)]), 1000);
    assert_eq!(
        price(&bundle, &v1, &[("BUS", &["A", "B", "C"], 0, 600)]),
        1800
    );
    assert_eq!(
        price(&bundle, &v1, &[("BUS", &["A", "B", "C", "D"], 0, 600)]),
        2400
    );
    // Two rides on one ticket pass through all three zones together.
    assert_eq!(
        price(
            &bundle,
            &v1,
            &[
                ("BUS", &["A", "B", "C"], 0, 600),
                ("RAIL", &["C", "D"], 900, 1200)
            ]
        ),
        2400
    );
}

#[test]
fn v2_leg_rules_match_networks_areas_and_media() {
    let bundle = import(
        with_v2(
            fare_feed(),
            &[
                "city_cash,City cash,2.00,EUR,cash",
                "city_card,City card,1.60,EUR,card",
                "rail_inner,Rail inner,3.00,EUR,",
                "rail_outer,Rail to outer,5.00,EUR,",
            ],
            &[
                "city,city,,,city_cash",
                "city,city,,,city_card",
                "rail_in,rail,inner,inner,rail_inner",
                "rail_out,rail,inner,outer,rail_outer",
            ],
            &[],
        ),
        1,
    );
    let v2 = options(TransitFareSource::GtfsV2);
    // Cheapest product of the leg group when no medium is asked for.
    assert_eq!(price(&bundle, &v2, &[("BUS", &["A", "D"], 0, 600)]), 1600);
    let cash = TransitFareOptions {
        fare_media_id: Some("cash".to_string()),
        ..v2.clone()
    };
    assert_eq!(price(&bundle, &cash, &[("BUS", &["A", "D"], 0, 600)]), 2000);
    assert_eq!(price(&bundle, &v2, &[("RAIL", &["A", "C"], 0, 600)]), 3000);
    assert_eq!(price(&bundle, &v2, &[("RAIL", &["A", "D"], 0, 600)]), 5000);
    // No rule from the outer area: the ride has no fare and counts as free.
    let router = router(bundle);
    let fare = router
        .journey_fare(&[], &TransitModeOptions::default(), &v2)
        .unwrap();
    assert!(fare.complete && fare.components.is_empty());
    assert_eq!(
        price(router.bundle(), &v2, &[("RAIL", &["D", "A"], 0, 600)]),
        0
    );
}

#[test]
fn v2_transfer_rules_apply_by_type_window_and_count() {
    let feed = |transfer_rules: &[&str]| {
        import(
            with_v2(
                fare_feed(),
                &[
                    "city,City,2.00,EUR,",
                    "rail,Rail,5.00,EUR,",
                    "transfer,Transfer,0.50,EUR,",
                    "through,Through ticket,6.00,EUR,",
                ],
                &["city,city,,,city", "rail,rail,,,rail"],
                transfer_rules,
            ),
            1,
        )
    };
    let v2 = options(TransitFareSource::GtfsV2);
    let two = |gap_s: u32| -> Vec<(&str, &[&str], u32, u32)> {
        vec![
            ("BUS", &["A", "B"], 0, 300),
            ("RAIL", &["B", "D"], 300 + gap_s, 600 + gap_s),
        ]
    };
    assert_eq!(price(&feed(&[]), &v2, &two(60)), 7000);
    // Type 0: the first leg's fare plus the transfer product.
    let type_0 = feed(&["city,rail,,1800,1,0,transfer"]);
    assert_eq!(price(&type_0, &v2, &two(60)), 2500);
    // Limit type 1 runs from the first departure to the second departure.
    assert_eq!(price(&type_0, &v2, &two(1500)), 2500);
    assert_eq!(price(&type_0, &v2, &two(1501)), 7000);
    // Limit type 2 runs from the first arrival.
    let from_arrival = feed(&["city,rail,,1800,2,0,transfer"]);
    assert_eq!(price(&from_arrival, &v2, &two(1800)), 2500);
    assert_eq!(price(&from_arrival, &v2, &two(1801)), 7000);
    // Type 1: both leg fares plus the transfer product; dearer than no
    // transfer, so the rider does not use it.
    assert_eq!(
        price(&feed(&["city,rail,,,,1,transfer"]), &v2, &two(60)),
        7000
    );
    // Type 2: the transfer product replaces both leg fares.
    assert_eq!(
        price(&feed(&["city,rail,,,,2,through"]), &v2, &two(60)),
        6000
    );
    // A free transfer with no product; the rule only runs city -> rail.
    let free = feed(&["city,rail,,,,0,"]);
    assert_eq!(price(&free, &v2, &two(60)), 2000);
    assert_eq!(
        price(
            &free,
            &v2,
            &[
                ("RAIL", &["A", "B"], 0, 300),
                ("BUS", &["B", "D"], 400, 900)
            ]
        ),
        7000
    );
    // transfer_count 1: one free city -> city transfer, then a new fare.
    let counted = feed(&["city,city,1,,,0,"]);
    let buses = |count: usize| -> Vec<(&str, &[&str], u32, u32)> {
        (0..count as u32)
            .map(|ride| -> (&str, &[&str], u32, u32) {
                ("BUS", &["A", "B"], ride * 1000, ride * 1000 + 300)
            })
            .collect()
    };
    assert_eq!(price(&counted, &v2, &buses(2)), 2000);
    assert_eq!(price(&counted, &v2, &buses(3)), 4000);
    assert_eq!(price(&counted, &v2, &buses(4)), 4000);
    // Unlimited (-1).
    assert_eq!(price(&feed(&["city,city,-1,,,0,"]), &v2, &buses(4)), 2000);
}

#[test]
fn request_models_price_by_route_mode_zone_and_distance() {
    let bundle = import(fare_feed(), 1);
    let bus: (&str, &[&str], u32, u32) = ("BUS", &["A", "B", "C"], 0, 600);
    let rail: (&str, &[&str], u32, u32) = ("RAIL", &["C", "D"], 900, 1200);
    assert_eq!(price(&bundle, &custom(eur(1.5)), &[bus, rail]), 3000);

    let mut model = eur(1.5);
    model.by_mode.insert(TransitMode::Rail, 4.0);
    assert_eq!(price(&bundle, &custom(model.clone()), &[bus, rail]), 5500);
    model.by_agency.insert("A".to_string(), 3.0);
    assert_eq!(price(&bundle, &custom(model.clone()), &[bus, rail]), 6000);
    model.by_route.insert("BUS".to_string(), 1.0);
    assert_eq!(price(&bundle, &custom(model.clone()), &[bus, rail]), 4000);
    model.zone_fares.push(TransitZoneFare {
        from_zone: Some("Z2".to_string()),
        to_zone: Some("Z3".to_string()),
        amount: 0.4,
    });
    assert_eq!(price(&bundle, &custom(model.clone()), &[bus, rail]), 1400);

    // 0.10 per kilometre over the two hops of the bus ride (~1.34 km).
    let mut per_km = eur(1.0);
    per_km.per_km = 0.1;
    let amount = price(&bundle, &custom(per_km), &[bus]);
    assert!((1130..=1140).contains(&amount), "{amount}");

    let mut unknown = eur(1.0);
    unknown.by_route.insert("NOPE".to_string(), 1.0);
    assert!(FareEngine::compile(&bundle, &custom(unknown)).is_err());
    assert!(FareEngine::compile(&bundle, &TransitFareOptions::default()).is_err());
}

#[test]
fn request_models_discount_transfers_inside_the_window_and_cap() {
    let bundle = import(fare_feed(), 1);
    let rides = |second_s: u32| -> Vec<(&str, &[&str], u32, u32)> {
        vec![
            ("BUS", &["A", "B"], 0, 300),
            ("RAIL", &["B", "C"], second_s, second_s + 300),
            ("BUS", &["C", "D"], second_s + 600, second_s + 900),
        ]
    };
    let mut model = eur(2.0);
    model.by_mode.insert(TransitMode::Rail, 3.0);
    let policy = |max_transfers, pay_difference| TransitFareTransferPolicy {
        across_feeds: false,
        window_s: 3600,
        fare: 0.25,
        max_transfers,
        pay_difference,
    };
    let with = |policy: Option<TransitFareTransferPolicy>| {
        custom(TransitFareModel {
            transfer: policy,
            ..model.clone()
        })
    };
    assert_eq!(price(&bundle, &with(None), &rides(600)), 7000);
    assert_eq!(
        price(&bundle, &with(Some(policy(None, false))), &rides(600)),
        2500
    );
    // Paying the difference: 2.00, then 0.25 + (3.00 - 2.00), then 0.25.
    assert_eq!(
        price(&bundle, &with(Some(policy(None, true))), &rides(600)),
        3500
    );
    // One transfer per ticket: the third ride is a new ticket.
    assert_eq!(
        price(&bundle, &with(Some(policy(Some(1), false))), &rides(600)),
        4250
    );
    // The second ride is inside the window, the third outside it.
    assert_eq!(
        price(&bundle, &with(Some(policy(None, false))), &rides(3300)),
        4250
    );

    let capped = TransitFareOptions {
        cap: Some(4.0),
        ..with(None)
    };
    assert_eq!(price(&bundle, &capped, &rides(600)), 4000);
}

/// The fare feed with flat route fares: bus 2.00, express train 5.00.
fn priced_request(optimize: Option<TransitFareOptimization>) -> TransitRouteRequest {
    let mut model = eur(2.0);
    model.by_route.insert("RAIL".to_string(), 5.0);
    let mut request = depart_at(hm(8, 0));
    request.destination = point("dest", 6.03);
    request.time.search_window_s = 2 * 3600;
    request.fares = Some(TransitFareOptions {
        optimize,
        ..custom(model)
    });
    request
}

fn optimize(objective: TransitFareObjective) -> TransitFareOptimization {
    TransitFareOptimization {
        objective,
        ..TransitFareOptimization::default()
    }
}

fn arrival_and_total(summary: &TransitRouteSummary) -> (u32, f64) {
    (
        summary.arrival_s.unwrap(),
        summary.fare.as_ref().unwrap().total,
    )
}

#[test]
fn results_carry_fares_only_when_asked() {
    let router = router(import(fare_feed(), 1));
    let mut plain = priced_request(None);
    let fares = plain.fares.take();
    let without = router.execute_route(&plain).unwrap();
    assert!(without.summary.fare.is_none());
    assert!(!serde_json::to_string(&without).unwrap().contains("fare"));

    plain.fares = fares;
    plain.alternatives.max_routes = 3;
    plain.alternatives.max_time_ratio = 8.0;
    let with = router.execute_route(&plain).unwrap();
    let fare = with.summary.fare.clone().unwrap();
    assert_eq!((fare.fare, fare.total, fare.complete), (5.0, 5.0, true));
    assert_eq!(fare.source, TransitFareSource::Custom);
    assert_eq!(fare.components.len(), 1);
    assert_eq!(fare.components[0].kind, TransitFareComponentKind::Fare);
    let transit_leg = with
        .legs
        .iter()
        .position(|leg| leg.leg_type == TransitLegType::Transit)
        .unwrap();
    assert_eq!(fare.components[0].leg_indexes, vec![transit_leg]);
    // Alternatives are priced too; the journey itself does not change.
    assert!(!with.alternatives.is_empty());
    assert!(
        with.alternatives
            .iter()
            .all(|alternative| alternative.summary.fare.is_some())
    );
    let mut stripped = with.clone();
    stripped.summary.fare = None;
    for alternative in &mut stripped.alternatives {
        alternative.summary.fare = None;
    }
    plain.fares = None;
    assert_eq!(
        serde_json::to_string(&stripped).unwrap(),
        serde_json::to_string(&router.execute_route(&plain).unwrap()).unwrap()
    );
    // The same fare from the legs alone.
    assert_eq!(
        router
            .journey_fare(
                &with.legs,
                &plain.modes,
                priced_request(None).fares.as_ref().unwrap()
            )
            .unwrap(),
        fare
    );

    let mut late = priced_request(None);
    late.time.datetime = fixture_datetime(hm(8, 50));
    late.time.arrive_by = true;
    let arrive_by = router.execute_route(&late).unwrap();
    assert_eq!(arrive_by.summary.fare.unwrap().total, 2.0);
}

#[test]
fn cost_aware_objectives_pick_between_fast_and_cheap() {
    let router = router(import(fare_feed(), 1));
    let (rail, bus) = ((hm(8, 15), 5.0), (hm(8, 40), 2.0));

    let pareto = router
        .execute_route(&priced_request(Some(optimize(
            TransitFareObjective::Pareto,
        ))))
        .unwrap();
    assert_eq!(arrival_and_total(&pareto.summary), rail);
    assert_eq!(pareto.alternatives.len(), 1);
    assert_eq!(arrival_and_total(&pareto.alternatives[0].summary), bus);
    let roles = |summary: &TransitRouteSummary| summary.fare.as_ref().unwrap().roles.clone();
    // Neither journey is nearer the middle; the earlier one is "balanced".
    assert_eq!(
        roles(&pareto.summary),
        ["fastest", "balanced", "fewest_transfers"]
    );
    assert!(roles(&pareto.alternatives[0].summary).contains(&"cheapest".to_string()));

    let run = |optimize: TransitFareOptimization| {
        let result = router
            .execute_route(&priced_request(Some(optimize)))
            .unwrap();
        assert!(result.alternatives.is_empty());
        result
    };
    let cheapest = run(optimize(TransitFareObjective::Cheapest));
    assert_eq!(arrival_and_total(&cheapest.summary), bus);
    let fastest = run(optimize(TransitFareObjective::Fastest));
    assert_eq!(arrival_and_total(&fastest.summary), rail);
    let budget = run(TransitFareOptimization {
        max_cost: Some(3.0),
        ..optimize(TransitFareObjective::Fastest)
    });
    assert_eq!(arrival_and_total(&budget.summary), bus);

    // The bus takes 25 minutes longer and saves 3.00: worth it below 7.20/h.
    let generalized = |value_of_time: f64| {
        run(TransitFareOptimization {
            value_of_time: Some(value_of_time),
            ..optimize(TransitFareObjective::GeneralizedCost)
        })
    };
    let patient = generalized(6.0);
    assert_eq!(arrival_and_total(&patient.summary), bus);
    assert_eq!(
        patient.summary.fare.as_ref().unwrap().generalized_cost,
        Some(2.0 + 6.0 * 40.0 / 60.0)
    );
    assert_eq!(arrival_and_total(&generalized(9.0).summary), rail);
    // Waiting weighs double: the bus leaves five minutes after the train.
    let impatient = run(TransitFareOptimization {
        value_of_time: Some(6.0),
        wait_time_factor: 2.0,
        ..optimize(TransitFareObjective::GeneralizedCost)
    });
    assert_eq!(arrival_and_total(&impatient.summary), rail);

    let broke = router
        .execute_route(&priced_request(Some(TransitFareOptimization {
            max_cost: Some(1.0),
            ..optimize(TransitFareObjective::Pareto)
        })))
        .unwrap();
    assert_eq!(broke.outcome, TransitOutcome::Unreachable);

    // Journeys later than the limit after the fastest one are left out.
    let narrow = router
        .execute_route(&priced_request(Some(TransitFareOptimization {
            max_extra_time_s: 600,
            ..optimize(TransitFareObjective::Pareto)
        })))
        .unwrap();
    assert!(narrow.alternatives.is_empty());

    let mut arrive_by = priced_request(Some(optimize(TransitFareObjective::Pareto)));
    arrive_by.time.arrive_by = true;
    assert!(router.execute_route(&arrive_by).is_err());
}

#[test]
fn street_costs_join_the_total_and_the_trade_off() {
    let router = router(import(fare_feed(), 1));
    // Origin 335 m west of A: a 4 minute walk or a 1 minute bicycle ride.
    let mut request = priced_request(Some(optimize(TransitFareObjective::Pareto)));
    request.origin = point("origin", 5.995);
    request.modes.access = vec![AccessMode::Walk, AccessMode::Bicycle];
    request.modes.mixed_access_egress = true;
    request.modes.max_access_distance_m = 500.0;
    request.modes.max_bicycle_access_distance_m = 500.0;
    request.time.datetime = fixture_datetime(hm(8, 3));
    let fares = request.fares.as_mut().unwrap();
    fares.street.insert(
        AccessMode::Bicycle,
        TransitStreetCost {
            flat: 1.0,
            per_min: 0.5,
            ..TransitStreetCost::default()
        },
    );
    let result = router.execute_route(&request).unwrap();
    // Only the bicycle makes the 08:05 train.
    let fast = result.summary.fare.as_ref().unwrap();
    assert_eq!(result.summary.arrival_s, Some(hm(8, 15)));
    assert_eq!(result.legs[0].street_mode, Some(AccessMode::Bicycle));
    assert!(fast.street_cost > 1.0 && fast.total == fast.fare + fast.street_cost);
    assert!(fast.components.iter().any(|component| {
        component.kind == TransitFareComponentKind::Street && component.leg_indexes == [0]
    }));
    // Walking to the bus costs the bus fare alone.
    let cheap = result.alternatives.last().unwrap();
    assert_eq!(cheap.legs[0].street_mode, Some(AccessMode::Walk));
    assert_eq!(arrival_and_total(&cheap.summary), (hm(8, 40), 2.0));
}

#[test]
fn bundles_keep_fares_and_load_without_them() {
    let with_fares = import(
        with_v2(
            with_v1(fare_feed(), &["FLAT,2.00,EUR,0,,3600"], &["FLAT,BUS,,,"]),
            &["city,City,2.00,EUR,"],
            &["city,city,,,city"],
            &["city,city,1,1800,1,0,"],
        ),
        1,
    );
    let path = temp_path("fares");
    write_transit_bundle(&path, &with_fares).unwrap();
    let loaded = read_transit_bundle(&path).unwrap();
    assert_eq!(loaded.fares, with_fares.fares);
    assert!(loaded.fares.as_ref().unwrap().v1.is_some());
    assert!(loaded.fares.as_ref().unwrap().v2.is_some());

    // A bundle written before fares existed ends after its two sections.
    let bytes = std::fs::read(&path).unwrap();
    let mut end = 8;
    for _ in 0..2 {
        let length = u64::from_le_bytes(bytes[end..end + 8].try_into().unwrap()) as usize;
        end += 8 + length;
    }
    assert!(end < bytes.len());
    std::fs::write(&path, &bytes[..end]).unwrap();
    let old = read_transit_bundle(&path).unwrap();
    assert!(old.fares.is_none());
    assert_eq!(old.connections.len(), with_fares.connections.len());
    // Writing it again adds nothing.
    write_transit_bundle(&path, &old).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), &bytes[..end]);
    let _ = std::fs::remove_file(&path);

    // Feeds without fare files or agency and zone ids carry no fare data.
    assert!(import(line_feed(), 1).fares.is_none());
    // A request model still prices them.
    let mut request = depart_at(hm(8, 0));
    request.fares = Some(custom(eur(1.25)));
    let result = router(import(line_feed(), 1))
        .execute_route(&request)
        .unwrap();
    assert_eq!(result.summary.fare.unwrap().total, 1.25);
}

/// Deterministic pseudo-random numbers.
struct Rng(u64);

impl Rng {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % bound
    }
}

/// A 4 x 3 grid of stops ~335 m apart, one zone and area per column, with
/// eight random lines in two networks running every 9 to 20 minutes.
fn random_fare_feed(seed: u64) -> GtfsFiles {
    let mut rng = Rng(seed);
    let (mut stops, mut areas) = (Vec::new(), Vec::new());
    for row in 0..3 {
        for column in 0..4 {
            stops.push(format!(
                "S{row}{column},S{row}{column},{},{},Z{column}",
                53.0 + f64::from(row) * 0.003,
                6.0 + f64::from(column) * 0.005
            ));
            areas.push(format!("R{column},S{row}{column}"));
        }
    }
    let (mut routes, mut trips, mut rows) = (Vec::new(), Vec::new(), Vec::new());
    for line in 0..8 {
        routes.push(format!("L{line},A,{line},Line {line},3,N{}", line % 2));
        let mut sequence = Vec::<String>::new();
        while sequence.len() < 3 + rng.next(3) as usize {
            let stop = format!("S{}{}", rng.next(3), rng.next(4));
            if !sequence.contains(&stop) {
                sequence.push(stop);
            }
        }
        let headway = 9 + rng.next(12) as u32;
        let hop = 2 + rng.next(6) as u32;
        let mut start = 7 * 60 + rng.next(10) as u32;
        let mut trip = 0;
        while start < 9 * 60 {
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
    let mut files = feed(&[], &[], &as_str(&trips), &as_str(&rows));
    files.insert(
        "stops.txt",
        csv(
            "stop_id,stop_name,stop_lat,stop_lon,zone_id",
            &as_str(&stops),
        ),
    );
    files.insert(
        "routes.txt",
        csv(
            "route_id,agency_id,route_short_name,route_long_name,route_type,network_id",
            &as_str(&routes),
        ),
    );
    files.insert("stop_areas.txt", csv("area_id,stop_id", &as_str(&areas)));
    // Fares V1: a zone-pair ticket valid 20 minutes, and a cheap single ride
    // on line 0.
    let mut attributes = vec!["L0,0.60,EUR,0,0,".to_string()];
    let mut rules = vec!["L0,L0,,,".to_string()];
    for from in 0..4_i32 {
        for to in 0..4_i32 {
            let fare_id = format!("Z{from}{to}");
            attributes.push(format!(
                "{fare_id},{:.2},EUR,0,,1200",
                1.0 + 0.7 * f64::from((from - to).abs())
            ));
            rules.push(format!("{fare_id},,Z{from},Z{to},"));
        }
    }
    files.insert(
        "fare_attributes.txt",
        csv(
            "fare_id,price,currency_type,payment_method,transfers,transfer_duration",
            &as_str(&attributes),
        ),
    );
    files.insert(
        "fare_rules.txt",
        csv(
            "fare_id,route_id,origin_id,destination_id,contains_id",
            &as_str(&rules),
        ),
    );
    // Fares V2: network N0 is flat, N1 costs more across columns; transfers
    // of each type with a time limit or a count.
    files.insert(
        "fare_products.txt",
        csv(
            "fare_product_id,fare_product_name,amount,currency",
            &[
                "flat,Flat,1.40,EUR",
                "near,Near,1.00,EUR",
                "far,Far,2.60,EUR",
                "change,Change,0.30,EUR",
                "through,Through,2.20,EUR",
            ],
        ),
    );
    let mut leg_rules = vec!["g0,N0,,,flat".to_string(), "far,N1,,,far".to_string()];
    for column in 0..4 {
        leg_rules.push(format!("near,N1,R{column},R{column},near"));
    }
    files.insert(
        "fare_leg_rules.txt",
        csv(
            "leg_group_id,network_id,from_area_id,to_area_id,fare_product_id",
            &as_str(&leg_rules),
        ),
    );
    files.insert(
        "fare_transfer_rules.txt",
        csv(
            "from_leg_group_id,to_leg_group_id,transfer_count,duration_limit,duration_limit_type,fare_transfer_type,fare_product_id",
            &[
                "g0,g0,1,900,1,0,",
                "g0,far,,1200,0,2,through",
                "near,g0,,600,2,0,change",
                "far,near,,900,3,1,",
            ],
        ),
    );
    files
}

/// Every journey of a request, by trying each boarding and each alighting.
struct Enumeration<'a> {
    bundle: &'a TransitBundle,
    departures: &'a crate::runtime::DepartureIndex,
    engine: &'a FareEngine,
    modes: &'a TransitModeOptions,
    search_end_s: u32,
    deadline_s: u32,
    egress: HashMap<u32, u32>,
    rides: Vec<Ride>,
    /// `(arrival, total, boardings)` of every journey found.
    found: BTreeSet<(u32, i64, u8)>,
}

impl Enumeration<'_> {
    fn visit(&mut self, stop: u32, time_s: u32, alighted: bool) {
        let here = &self.bundle.stops[stop as usize];
        if alighted {
            if let Some(egress_s) = self.egress.get(&stop)
                && time_s + egress_s <= self.deadline_s
            {
                let fare = self.engine.capped(self.engine.price_rides(&self.rides).0);
                self.found
                    .insert((time_s + egress_s, fare, self.rides.len() as u8));
            }
            for (other, there) in self.bundle.stops.iter().enumerate() {
                let distance_m = haversine_m(here.lon, here.lat, there.lon, there.lat);
                if other as u32 != stop && distance_m <= self.modes.max_transfer_distance_m {
                    let walk_s = seconds_for_distance(distance_m, self.modes.walk_speed_kph);
                    self.visit(
                        other as u32,
                        time_s + self.modes.transfer_slack_s + walk_s,
                        false,
                    );
                }
            }
        }
        if self.rides.len() > usize::from(self.modes.max_transfers) {
            return;
        }
        let ready_s = time_s
            + self.modes.board_slack_s
            + if alighted {
                self.modes.transfer_slack_s
            } else {
                0
            };
        for &first in &self.departures.by_stop[stop as usize] {
            let boarding = self.bundle.connections[first as usize];
            if boarding.departure_s < ready_s || !boarding.pickup_allowed {
                continue;
            }
            let mut zones = self.engine.stop_zone_bit(stop);
            let mut distance_m = 0.0;
            let mut cursor = first;
            while let Some(connection) = self.bundle.connections.get(cursor as usize) {
                if connection.departure_s > self.search_end_s
                    || connection.arrival_s > self.deadline_s
                {
                    break;
                }
                let to = connection.to_stop_index;
                zones |= self.engine.stop_zone_bit(to);
                let (a, b) = (
                    &self.bundle.stops[connection.from_stop_index as usize],
                    &self.bundle.stops[to as usize],
                );
                distance_m += haversine_m(a.lon, a.lat, b.lon, b.lat);
                if connection.drop_off_allowed {
                    self.rides.push(Ride {
                        route: boarding.route_index,
                        board_stop: stop,
                        alight_stop: to,
                        departure_s: boarding.departure_s,
                        arrival_s: connection.arrival_s,
                        zones,
                        distance_m,
                    });
                    self.visit(to, connection.arrival_s, true);
                    self.rides.pop();
                }
                cursor = self.departures.next_connection[cursor as usize];
            }
        }
    }
}

fn pareto(found: &BTreeSet<(u32, i64, u8)>) -> BTreeSet<(u32, i64, u8)> {
    found
        .iter()
        .filter(|journey| {
            !found.iter().any(|other| {
                other != *journey
                    && other.0 <= journey.0
                    && other.1 <= journey.1
                    && other.2 <= journey.2
            })
        })
        .copied()
        .collect()
}

#[test]
fn cost_aware_search_matches_exhaustive_enumeration() {
    let mut by_route = BTreeMap::new();
    for line in 0..8 {
        by_route.insert(format!("L{line}"), 0.8 + 0.45 * f64::from(line % 4));
    }
    let mut priced_by_distance = eur(0.5);
    priced_by_distance.per_km = 0.9;
    let models = [
        options(TransitFareSource::GtfsV1),
        options(TransitFareSource::GtfsV2),
        custom(TransitFareModel {
            by_route,
            transfer: Some(TransitFareTransferPolicy {
                across_feeds: false,
                window_s: 900,
                fare: 0.2,
                max_transfers: Some(1),
                pay_difference: true,
            }),
            ..eur(1.0)
        }),
        TransitFareOptions {
            cap: Some(2.5),
            ..custom(priced_by_distance)
        },
    ];
    let (mut compared, mut trade_offs) = (0, 0);
    for seed in [5, 23, 77, 131, 402] {
        let bundle = import(random_fare_feed(seed), 1);
        let departures = build_departures_by_stop(&bundle);
        let prepared = router(bundle.clone());
        let mut rng = Rng(seed * 11 + 3);
        for case in 0..80 {
            let fares = &models[case % models.len()];
            let mut request = depart_at(hm(7, 0) + rng.next(80) as u32 * 60);
            request.origin.lon = 6.0 + rng.next(4) as f64 * 0.005;
            request.origin.lat = 53.0 + rng.next(3) as f64 * 0.003;
            request.destination.lon = 6.0 + rng.next(4) as f64 * 0.005;
            request.destination.lat = 53.0 + rng.next(3) as f64 * 0.003;
            request.modes.max_transfers = rng.next(3) as u8;
            request.modes.max_transfer_distance_m = [0.0, 400.0][rng.next(2) as usize];
            request.time.search_window_s = 3600;
            let fastest = prepared.execute_route(&request).unwrap();
            let Some(fastest_s) = fastest.summary.arrival_s else {
                continue;
            };
            let extra_s = 2400;
            request.fares = Some(TransitFareOptions {
                optimize: Some(TransitFareOptimization {
                    max_extra_time_s: extra_s,
                    max_journeys: 1000,
                    ..TransitFareOptimization::default()
                }),
                ..fares.clone()
            });
            let engine = FareEngine::compile(&bundle, fares).unwrap();
            let departure_s = fastest.summary.departure_s;
            let mut enumeration = Enumeration {
                bundle: &bundle,
                departures: &departures,
                engine: &engine,
                modes: &request.modes,
                search_end_s: departure_s + request.time.search_window_s,
                deadline_s: fastest_s + extra_s,
                egress: HashMap::new(),
                rides: Vec::new(),
                found: BTreeSet::new(),
            };
            // 100 m radii: each endpoint reaches the stop it stands on.
            let stop_at = |point: &TransitPoint| {
                bundle
                    .stops
                    .iter()
                    .position(|stop| stop.lon == point.lon && stop.lat == point.lat)
                    .unwrap() as u32
            };
            enumeration.egress.insert(stop_at(&request.destination), 0);
            enumeration.visit(stop_at(&request.origin), departure_s, false);
            let expected = pareto(&enumeration.found);

            for (label, router_result) in [
                ("prepared", prepared.execute_route(&request).unwrap()),
                ("one-off", execute_transit_route(&bundle, &request).unwrap()),
            ] {
                let actual = std::iter::once(&router_result.summary)
                    .chain(router_result.alternatives.iter().map(|a| &a.summary))
                    .map(|summary| {
                        let fare = summary.fare.as_ref().unwrap();
                        (
                            summary.arrival_s.unwrap(),
                            to_milli(fare.total),
                            summary.boarding_count,
                        )
                    })
                    .collect::<BTreeSet<_>>();
                assert_eq!(
                    actual, expected,
                    "seed {seed} case {case} {label}: {request:?}"
                );
            }
            // The single-objective searches agree with the set.
            let single = |objective, value_of_time| {
                let mut request = request.clone();
                let optimize = request.fares.as_mut().unwrap().optimize.as_mut().unwrap();
                optimize.objective = objective;
                optimize.value_of_time = value_of_time;
                let summary = prepared.execute_route(&request).unwrap().summary;
                (
                    summary.arrival_s.unwrap(),
                    to_milli(summary.fare.as_ref().unwrap().total),
                )
            };
            let cheapest = expected.iter().map(|j| (j.1, j.0)).min().unwrap();
            assert_eq!(
                single(TransitFareObjective::Cheapest, None),
                (cheapest.1, cheapest.0),
                "seed {seed} case {case}"
            );
            let value_of_time = 4.0;
            let cost = |journey: (u32, i64)| {
                journey.1 as f64 / 1000.0
                    + value_of_time * f64::from(journey.0 - departure_s) / 3600.0
            };
            let generalized = single(TransitFareObjective::GeneralizedCost, Some(value_of_time));
            let best = expected
                .iter()
                .map(|j| cost((j.0, j.1)))
                .fold(f64::INFINITY, f64::min);
            assert!(
                (cost(generalized) - best).abs() < 2e-3,
                "seed {seed} case {case}: {} vs {best}",
                cost(generalized)
            );
            compared += 1;
            trade_offs += usize::from(expected.len() > 1);
        }
    }
    assert!(compared > 120, "only {compared} requests had a journey");
    assert!(
        trade_offs > 15,
        "only {trade_offs} requests had a trade-off"
    );
}

#[test]
fn scenario_overlays_keep_fares_for_added_stops_and_routes() {
    let base = import(with_v1(fare_feed(), &["FLAT,2.00,EUR,0,,3600"], &[]), 1);
    let fares = base.fares.clone().unwrap();
    let grown = fares
        .clone()
        .resized(base.stops.len() + 2, base.routes.len() + 1);
    assert_eq!(grown.stop_zone.len(), base.stops.len() + 2);
    assert_eq!(grown.route_agency.len(), base.routes.len() + 1);
    assert_eq!(grown.stop_zone[..base.stops.len()], fares.stop_zone[..]);
    assert_eq!(grown.stop_zone[base.stops.len()], FARE_NONE);
    assert_eq!(grown.v1, fares.v1);
}
