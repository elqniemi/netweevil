use super::*;

/// The line A -> B of one feed, the line B -> C of another one. The second
/// feed also has a slow line A -> C.
fn feeds() -> [Arc<PreparedTransitRouter>; 2] {
    [
        load(
            "first",
            feed(
                &["A,A,53.0,6.0", "B,B,53.0,6.01"],
                &["R1,1,Line 1,3"],
                &["R1,WEEK,T1,B"],
                &["T1,08:05:00,08:05:00,A,1", "T1,08:10:00,08:10:00,B,2"],
            ),
        ),
        load(
            "second",
            feed(
                &["A,A,53.0,6.0", "B,B,53.0,6.01", "C,C,53.0,6.02"],
                &["R2,2,Line 2,3", "SLOW,3,Line 3,3"],
                &["R2,WEEK,T2,C", "SLOW,WEEK,T3,C"],
                &[
                    "T2,08:15:00,08:15:00,B,1",
                    "T2,08:20:00,08:20:00,C,2",
                    "T3,08:05:00,08:05:00,A,1",
                    "T3,08:50:00,08:50:00,C,2",
                ],
            ),
        ),
    ]
}

fn fares(view: &NetworkView, options: serde_json::Value) -> anyhow::Result<TransitRouteResult> {
    let mut request = depart_at(hm(8, 0));
    request.fares = Some(serde_json::from_value(options).unwrap());
    view.execute_route(&request, None)
}

#[test]
fn a_ticket_ends_where_the_feed_ends() {
    let [first, second] = feeds();
    let view = joined(&[&first, &second]);
    let model = |across: bool| {
        serde_json::json!({"model": {
            "currency": "EUR", "boarding_fare": 2.0, "by_route": {"R2": 3.0},
            "transfer": {"window_s": 3600, "pay_difference": true, "across_feeds": across},
        }})
    };
    let fare = |options| {
        let result = fares(&view, options).unwrap();
        let fare = result.summary.fare.clone().unwrap();
        assert!(fare.complete);
        (fare.total, fare.components.len(), result)
    };
    let (total, lines, result) = fare(model(false));
    assert_eq!((total, lines), (5.0, 2));
    let feeds = |result: &TransitRouteResult| {
        let fare = result.summary.fare.as_ref().unwrap();
        fare.components
            .iter()
            .map(|line| line.feed_id.clone().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(feeds(&result), ["first", "second"]);
    // The second ride pays what it costs more.
    assert_eq!(fare(model(true)).0, 3.0);
    // A route that no feed has is a mistake.
    let mut unknown = model(false);
    unknown["model"]["by_route"] = serde_json::json!({"R9": 1.0});
    assert!(
        fares(&view, unknown)
            .unwrap_err()
            .to_string()
            .contains("R9")
    );
}

#[test]
fn currencies_are_listed_apart_until_the_request_converts_them() {
    let [first, second] = feeds();
    let view = joined(&[&first, &second]);
    let mut options = serde_json::json!({"feeds": {
        "first": {"model": {"currency": "EUR", "boarding_fare": 2.0}},
        "second": {"model": {"currency": "DKK", "boarding_fare": 30.0, "by_route": {"SLOW": 7.5}}},
    }});
    let result = fares(&view, options.clone()).unwrap();
    let fare = result.summary.fare.unwrap();
    assert!(fare.total.is_nan());
    assert!(serde_json::to_value(&fare).unwrap()["total"].is_null());
    let listed = fare
        .by_currency
        .iter()
        .map(|amount| (amount.currency.as_str(), amount.fare))
        .collect::<Vec<_>>();
    assert_eq!(listed, [("DKK", 30.0), ("EUR", 2.0)]);

    options["optimize"] = serde_json::json!({"objective": "cheapest"});
    let error = fares(&view, options.clone()).unwrap_err().to_string();
    assert!(error.contains("exchange_rates"), "{error}");
    options["currency"] = "EUR".into();
    options["exchange_rates"] = serde_json::json!({"DKK": 0.134});
    let cheapest = fares(&view, options.clone()).unwrap();
    assert_eq!(rides(&cheapest.legs), [("T3", hm(8, 5), hm(8, 50))]);
    let fare = cheapest.summary.fare.unwrap();
    assert_eq!((fare.currency.as_str(), fare.total), ("EUR", 1.005));
    options["optimize"] = serde_json::json!({"objective": "pareto"});
    let pareto = fares(&view, options).unwrap();
    assert_eq!(pareto.summary.fare.unwrap().total, 6.02);
    assert_eq!(pareto.alternatives.len(), 1);
}

#[test]
fn a_feed_without_fares_leaves_the_fare_incomplete() {
    let [first, second] = feeds();
    let view = joined(&[&first, &second]);
    assert!(fares(&view, serde_json::json!({})).is_err());
    let options = serde_json::json!({"feeds": {
        "first": {"model": {"currency": "EUR", "boarding_fare": 2.0}},
    }});
    let fare = fares(&view, options).unwrap().summary.fare.unwrap();
    assert_eq!((fare.total, fare.complete), (2.0, false));
}
