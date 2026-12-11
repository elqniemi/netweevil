use serde_json::json;

use super::*;

fn sample() -> PlanResult {
    let line = |shift: f64| json!({"type": "LineString", "coordinates": [[6.5, 53.2], [6.6, 53.2 + shift]]});
    let values = |time: f64| json!({"travel_time_s": time});
    serde_json::from_value(json!({
        "plan": {"id": "works", "label": "Road <works>", "version": 2, "analysis": "od"},
        "baseline": {"id": "baseline", "status": 200, "scenario": {}},
        "scenarios": [
            {"id": "closed", "label": "Bridge closed", "status": 200,
             "scenario": {"changes": [{"change": "bridge/0", "kind": "close", "edges": 2}],
                          "warnings": ["one warning"]},
             "difference": {"compared": 3, "unchanged": 1, "changed": 1, "gained": 0, "lost": 1, "items_omitted": 0, "measure": "travel_time_s",
                "items": [
                    {"key": {"origin": "a", "destination": "b"}, "state": "changed",
                     "baseline": values(60.0), "scenario": values(90.5), "change": values(30.5),
                     "geometry": line(0.1), "baseline_geometry": line(0.0)},
                    {"key": {"origin": "a", "destination": "c"}, "state": "lost",
                     "baseline": values(40.0), "geometry": {"type": "Point", "coordinates": [6.55, 53.25]}}
                ]}},
            {"id": "broken", "status": 409, "scenario": {}, "error": {"error": "conflicting changes"}}
        ],
        "indicators": [{"name": "mean_travel_time_s", "unit": "s", "better": "lower", "baseline": 50.0,
            "values": [{"scenario": "closed", "value": 90.5, "change": 30.5, "change_percent": 50.8},
                       {"scenario": "broken", "value": null, "change": null, "change_percent": null}]}],
        "charts": [{"id": "indicators", "kind": "bar", "title": "Change", "unit": "%",
            "axis": ["mean_travel_time_s"],
            "series": [{"scenario": "closed", "values": [50.8]}, {"scenario": "broken", "values": [null]}]}],
        "rerun": {"analysis": "od", "base": {"dataset_id": "grid", "profiles": {"car": "abc"}}}
    }))
    .unwrap()
}

/// Every format opens again and holds the differences.
#[test]
fn each_export_opens_again() {
    let directory = std::env::temp_dir().join(format!("netweevil-plan-{}", std::process::id()));
    let result = sample();
    let write = |format: PlanFormat, kind| {
        let path = directory.join(format!("plan.{}", format.extension()));
        write_plan(&result, format, kind, &path).unwrap();
        path
    };
    let differences = PlanTableKind::Differences;

    let geojson = std::fs::read(write(PlanFormat::Geojson, differences)).unwrap();
    let geojson = serde_json::from_slice::<Value>(&geojson).unwrap();
    let features = geojson["features"].as_array().unwrap();
    assert_eq!(features.len(), 3, "the moved item has two sides");
    assert_eq!(features[0]["properties"]["change_travel_time_s"], 30.5);
    assert_eq!(features[1]["properties"]["side"], "baseline");
    assert_eq!(geojson["indicators"][0]["baseline"], 50.0);

    let package = rusqlite::Connection::open(write(PlanFormat::Geopackage, differences)).unwrap();
    let count = |sql: &str| {
        package
            .query_row(sql, [], |row| row.get::<_, f64>(0))
            .unwrap()
    };
    assert_eq!(count("SELECT count(*) FROM gpkg_contents"), 4.0);
    assert_eq!(count("SELECT count(*) FROM differences"), 2.0);
    assert_eq!(
        count("SELECT count(*) FROM differences_point WHERE state = 'lost'"),
        1.0
    );
    assert_eq!(
        count("SELECT change_travel_time_s FROM differences_line"),
        30.5
    );
    assert_eq!(
        count("SELECT value FROM indicators WHERE scenario = 'closed'"),
        90.5
    );

    let csv = std::fs::read_to_string(write(PlanFormat::Csv, differences)).unwrap();
    let mut lines = csv.lines();
    let header = "scenario,state,destination,origin,baseline_travel_time_s,scenario_travel_time_s,change_travel_time_s,geometry_wkt";
    assert_eq!(lines.next(), Some(header));
    assert!(
        lines
            .next()
            .unwrap()
            .starts_with("closed,changed,b,a,60.0,90.5,30.5,")
    );
    let csv = std::fs::read_to_string(write(PlanFormat::Csv, PlanTableKind::Indicators)).unwrap();
    assert!(
        csv.contains("mean_travel_time_s,,,s,lower,closed,50.0,90.5,30.5,50.8"),
        "{csv}"
    );

    let arrow = std::fs::File::open(write(PlanFormat::Arrow, differences)).unwrap();
    let (schema, batches) = netweevil_columnar::decode_ipc_stream(arrow).unwrap();
    assert_eq!((schema.fields().len(), batches[0].num_rows()), (8, 2));

    let parquet = std::fs::File::open(write(PlanFormat::Parquet, differences)).unwrap();
    let parquet = parquet::file::reader::SerializedFileReader::new(parquet).unwrap();
    let file = parquet::file::reader::FileReader::metadata(&parquet).file_metadata();
    assert_eq!(file.num_rows(), 2);
    let geo = file
        .key_value_metadata()
        .unwrap()
        .iter()
        .any(|entry| entry.key == "geo");
    assert!(geo, "the file is GeoParquet");
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn the_report_holds_every_part_and_escapes_text() {
    let html = render_plan_html(&[sample()]);
    for part in [
        "Road &lt;works&gt;",
        "<strong>broken</strong> has no result: conflicting changes",
        "mean travel time s",
        "Difference maps",
        "+30.5 travel time s",
        "Largest differences: Bridge closed",
        "Warning: one warning",
        "<dt>Dataset</dt>",
    ] {
        assert!(html.contains(part), "{part}\n{html}");
    }
    assert!(!html.contains("NaN") && !html.contains("<script"));
}
