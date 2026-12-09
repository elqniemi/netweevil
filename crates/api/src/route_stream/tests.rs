use netweevil_client::{Client, RouteStream, RouteStreamOptions};
use netweevil_columnar::frames::{
    RouteRequestFrame, STATUS_CANCELLED, STATUS_ERROR, STATUS_NO_SNAP, STATUS_OK,
};
use netweevil_query::BarebonesGeometry;
use serde_json::{Value, json};

use crate::arrow::tests::{blocking, serve};
use crate::traffic::tests::state;

const NEAR: [f64; 4] = [6.0, 53.0, 6.002, 53.0];
const SHORT: [f64; 4] = [6.001, 53.0, 6.002, 53.0];
const UNSNAPPED: [f64; 4] = [6.0, 53.0, 7.0, 54.0];

fn options() -> RouteStreamOptions {
    RouteStreamOptions {
        snap_max_distance_m: Some(10.0),
        geometry: BarebonesGeometry::Polyline6,
        max_in_flight: 3,
        ..RouteStreamOptions::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stream_routes_equal_barebones_routes() {
    let url = serve(state()).await;
    blocking(move || {
        let client = Client::new(&url, None).unwrap();
        let mut stream = client.route_stream(&options()).unwrap();
        // More pairs than the in-flight window.
        let pairs = [NEAR, SHORT, UNSNAPPED, NEAR, SHORT, NEAR, UNSNAPPED, SHORT];
        let answers = stream.route_many(&pairs).unwrap();
        assert_eq!(answers.len(), pairs.len());
        for (index, (pair, answer)) in pairs.iter().zip(&answers).enumerate() {
            assert_eq!(answer.id as usize, index);
            let reply = client
                .request(
                    "POST",
                    "/v1/route/barebones",
                    Some("application/json"),
                    &serde_json::to_vec(&json!({"request": {
                        "origin": [pair[0], pair[1]], "destination": [pair[2], pair[3]],
                        "snap_max_distance_m": 10, "geometry": "polyline6"
                    }}))
                    .unwrap(),
                )
                .unwrap();
            let json: Value = serde_json::from_slice(&reply.body).unwrap();
            if json["status"] == "ok" {
                assert_eq!(answer.status, STATUS_OK);
                assert_eq!(json!(answer.travel_time_s), json["travel_time_s"]);
                assert_eq!(json!(answer.distance_m), json["distance_m"]);
                assert_eq!(json!(answer.generalized_cost), json["generalized_cost"]);
                assert_eq!(
                    json!(String::from_utf8(answer.extra.clone()).unwrap()),
                    json["geometry"]
                );
            } else {
                assert_eq!(json["status"], "no_snap");
                assert_eq!(answer.status, STATUS_NO_SNAP);
                assert!(answer.travel_time_s.is_nan());
                assert!(answer.extra.is_empty());
            }
        }

        // A single route, then an invalid coordinate as an error answer.
        assert_eq!(stream.route(NEAR).unwrap().status, STATUS_OK);
        let error = stream.route([6.0, 95.0, 6.0, 53.0]).unwrap_err();
        assert!(error.message.contains("origin"), "{}", error.message);

        // Unknown ops are answered; cancelling a finished request is ignored.
        stream
            .send(&[
                RouteRequestFrame::cancel(77),
                RouteRequestFrame {
                    op: 9,
                    ..RouteRequestFrame::route(5, NEAR)
                },
                RouteRequestFrame::route(6, NEAR),
            ])
            .unwrap();
        let mut answers = [stream.recv().unwrap(), stream.recv().unwrap()];
        answers.sort_by_key(|answer| answer.id);
        assert_eq!((answers[0].id, answers[0].status), (5, STATUS_ERROR));
        assert_eq!((answers[1].id, answers[1].status), (6, STATUS_OK));

        // After the sending side closes, the server ends the stream.
        stream.finish().unwrap();
        assert!(stream.recv().is_err());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stream_cancels_queued_requests_and_refuses_plain_requests() {
    let url = serve(state()).await;
    blocking(move || {
        let client = Client::new(&url, None).unwrap();
        // Many requests and their cancels in one write: a request is either
        // answered or cancelled, and every one gets exactly one answer.
        let mut stream = client
            .route_stream(&RouteStreamOptions {
                max_in_flight: 4096,
                ..options()
            })
            .unwrap();
        let count = 2000_u32;
        let mut frames = Vec::new();
        for id in 0..count {
            frames.push(RouteRequestFrame::route(id, NEAR));
        }
        for id in 0..count {
            frames.push(RouteRequestFrame::cancel(id));
        }
        stream.send(&frames).unwrap();
        let mut seen = vec![false; count as usize];
        for _ in 0..count {
            let answer = stream.recv().unwrap();
            assert!(matches!(answer.status, STATUS_OK | STATUS_CANCELLED));
            assert!(!std::mem::replace(&mut seen[answer.id as usize], true));
        }

        let reply = client
            .request("GET", "/v1/stream/routes", None, &[])
            .unwrap();
        assert_eq!(reply.status, 426);
        let error = RouteStream::connect(
            &url,
            &RouteStreamOptions {
                profile_id: Some("missing".into()),
                ..options()
            },
        )
        .err()
        .unwrap();
        assert_eq!(error.status, Some(404));
        assert!(error.message.contains("unknown profile_id"));
    })
    .await;
}
