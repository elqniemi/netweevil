use std::path::PathBuf;
use std::sync::Arc;

use h3o::Resolution;
use serde_json::{Map, Value, json};

use crate::write::{ZoneTarget, cell_zone, polygon_zones};
use crate::*;

/// Fresh directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "netweevil-demand-{tag}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Census-like polygons in Groningen: a 1.2 km square with a hole, a
/// two-part multipolygon and a tiny polygon inside one cell.
fn census() -> Value {
    json!({
        "type": "FeatureCollection",
        "features": [
            {"type": "Feature", "properties": {"code": "BU01", "population": 1234},
             "geometry": {"type": "Polygon", "coordinates": [
                [[6.55, 53.20], [6.568, 53.20], [6.568, 53.211], [6.55, 53.211], [6.55, 53.20]],
                [[6.555, 53.203], [6.56, 53.203], [6.56, 53.206], [6.555, 53.206], [6.555, 53.203]]]}},
            {"type": "Feature", "properties": {"code": "BU02", "population": "567,5"},
             "geometry": {"type": "MultiPolygon", "coordinates": [
                [[[6.58, 53.22], [6.59, 53.22], [6.59, 53.225], [6.58, 53.22]]],
                [[[6.60, 53.22], [6.61, 53.22], [6.61, 53.23], [6.60, 53.23], [6.60, 53.22]]]]}},
            {"type": "Feature", "properties": {"code": "BU03", "population": 9},
             "geometry": {"type": "Polygon", "coordinates": [
                [[6.5701, 53.2301], [6.5702, 53.2301], [6.5702, 53.2302], [6.5701, 53.2301]]]}},
            {"type": "Feature", "properties": {"code": "BU04", "population": -99997},
             "geometry": {"type": "Polygon", "coordinates": [
                [[6.62, 53.22], [6.63, 53.22], [6.63, 53.23], [6.62, 53.22]]]}}
        ]
    })
}

fn census_features() -> Vec<Feature> {
    let options = ReadOptions {
        id_column: Some("code".into()),
        ..ReadOptions::default()
    };
    geojson_features(&census(), &options).unwrap()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}

#[test]
fn area_share_keeps_the_total_on_every_resolution() {
    let features = census_features();
    for resolution in [Resolution::Seven, Resolution::Nine, Resolution::Eleven] {
        let options = DistributeOptions {
            value_column: Some("population"),
            resolution: Some(resolution),
            ..DistributeOptions::default()
        };
        let (Distributed::Cells(cells), report) = distribute(&features, &options).unwrap() else {
            panic!("cells expected");
        };
        assert_eq!(report.skipped, 1, "the suppressed value is skipped");
        assert!(close(report.source_total, 1234.0 + 567.5 + 9.0));
        let sum = cells.iter().map(|(_, value)| value).sum::<f64>();
        assert!(close(sum, report.source_total), "{resolution}: {sum}");
        assert!(
            cells
                .iter()
                .all(|(cell, value)| *value > 0.0 && cell.resolution() == resolution)
        );
    }
}

#[test]
fn overlap_areas_add_up_to_the_polygon_area() {
    let features = census_features();
    let Geometry::Polygons(polygons) = &features[0].geometry else {
        panic!()
    };
    let polygon = &polygons[0];
    let area = polygon.area_m2();
    // 1.2 km by 1.22 km minus a 333 m by 334 m hole.
    assert!(
        (area - (1_199.0 * 1_223.0 - 333.0 * 334.0)).abs() / area < 0.01,
        "{area}"
    );
    for resolution in [Resolution::Eight, Resolution::Ten] {
        let overlaps = polygon.cell_overlaps(resolution);
        let sum = overlaps.iter().map(|(_, area)| area).sum::<f64>();
        assert!(
            (sum - area).abs() / area < 1e-6,
            "{resolution}: {sum} vs {area}"
        );
    }
    // A cell in the hole gets nothing.
    let hole = netweevil_h3::cell_at(6.5575, 53.2045, Resolution::Eleven).unwrap();
    assert_eq!(polygon.intersection_area_m2(hole), 0.0);
    assert!(polygon.contains([6.551, 53.201]) && !polygon.contains([6.5575, 53.2045]));
}

#[test]
fn share_and_area_measures() {
    let features = census_features();
    let options = DistributeOptions {
        resolution: Some(Resolution::Nine),
        measure: CellMeasure::Share,
        ..DistributeOptions::default()
    };
    let (Distributed::Cells(cells), _) = distribute(&features, &options).unwrap() else {
        panic!()
    };
    assert!(cells.iter().all(|(_, share)| *share > 0.0 && *share <= 1.0));
    assert!(cells.iter().any(|(_, share)| close(*share, 1.0)));
    let options = DistributeOptions {
        measure: CellMeasure::Area,
        ..options
    };
    let (Distributed::Cells(cells), _) = distribute(&features[..1], &options).unwrap() else {
        panic!()
    };
    let total = cells.iter().map(|(_, area)| area).sum::<f64>();
    assert!((total - features[0].geometry.area_m2()).abs() < 1.0);
}

#[test]
fn dasymetric_distribution_onto_buildings() {
    let features = census_features();
    // Three buildings in BU01 (one in the hole), none in BU02, one outside.
    let targets = vec![
        PointTarget {
            id: "b1".into(),
            lon: 6.552,
            lat: 53.201,
            weight: 300.0,
            properties: Map::new(),
        },
        PointTarget {
            id: "b2".into(),
            lon: 6.565,
            lat: 53.209,
            weight: 100.0,
            properties: Map::new(),
        },
        PointTarget {
            id: "b3".into(),
            lon: 6.5575,
            lat: 53.2045,
            weight: 50.0,
            properties: Map::new(),
        },
        PointTarget {
            id: "b4".into(),
            lon: 7.0,
            lat: 53.0,
            weight: 10.0,
            properties: Map::new(),
        },
    ];
    let options = DistributeOptions {
        value_column: Some("population"),
        targets: Some(&targets),
        ..DistributeOptions::default()
    };
    let (Distributed::Points(points), report) = distribute(&features, &options).unwrap() else {
        panic!()
    };
    let by_id = |id: &str| points.iter().find(|point| point.id == id).unwrap();
    assert!(close(by_id("b1").weight, 1234.0 * 0.75));
    assert!(close(by_id("b2").weight, 1234.0 * 0.25));
    assert_eq!(by_id("b1").properties["zone"], json!("BU01"));
    // BU02 and BU03 have no buildings and stay at their centroids.
    assert!(close(by_id("BU02").weight, 567.5));
    assert_eq!(report.polygons_without_targets, 2);
    assert_eq!(report.targets_outside, 2);
    assert!(close(report.output_total, report.source_total));
    // The same onto cells.
    let options = DistributeOptions {
        resolution: Some(Resolution::Eight),
        ..options
    };
    let (Distributed::Cells(cells), report) = distribute(&features, &options).unwrap() else {
        panic!()
    };
    assert!(close(
        cells.iter().map(|(_, v)| v).sum::<f64>(),
        report.source_total
    ));
}

#[test]
fn points_pass_through_and_split_multipoints() {
    let document = json!({"type": "FeatureCollection", "features": [
        {"type": "Feature", "id": "a", "properties": {"jobs": 10},
         "geometry": {"type": "Point", "coordinates": [6.56, 53.21]}},
        {"type": "Feature", "id": "b", "properties": {"jobs": 6},
         "geometry": {"type": "MultiPoint", "coordinates": [[6.57, 53.21], [6.58, 53.21]]}},
        {"type": "Feature", "id": "c", "properties": {"jobs": 4},
         "geometry": {"type": "LineString", "coordinates": [[6.57, 53.21], [6.58, 53.21]]}}
    ]});
    let features = geojson_features(&document, &ReadOptions::default()).unwrap();
    let options = DistributeOptions {
        value_column: Some("jobs"),
        ..DistributeOptions::default()
    };
    let (Distributed::Points(points), report) = distribute(&features, &options).unwrap() else {
        panic!()
    };
    assert_eq!(
        points
            .iter()
            .map(|p| (p.id.as_str(), p.weight))
            .collect::<Vec<_>>(),
        [("a", 10.0), ("b#0", 3.0), ("b#1", 3.0)]
    );
    assert_eq!(report.skipped, 1, "lines are skipped");
    assert!(close(report.source_total, 16.0));
}

#[test]
fn reads_csv_with_coordinates_semicolons_and_decimal_commas() {
    let text = "id;longitude;latitude;inwoners\nA;6,56;53,21;120\nB;6.57;53.22;\n";
    let features = csv_features(text, &ReadOptions::default()).unwrap();
    assert_eq!(features.len(), 2);
    assert_eq!(features[0].geometry, Geometry::Points(vec![[6.56, 53.21]]));
    assert_eq!(features[0].id, "A");
    assert_eq!(
        feature_value(&features[0], Some("inwoners")).unwrap(),
        Some(120.0)
    );
    assert_eq!(feature_value(&features[1], Some("inwoners")).unwrap(), None);
}

#[test]
fn reads_csv_with_wkt() {
    let text = "name,wkt,value\n\
        square,\"POLYGON ((6.55 53.2, 6.56 53.2, 6.56 53.21, 6.55 53.21, 6.55 53.2), (6.552 53.202, 6.553 53.202, 6.553 53.203, 6.552 53.202))\",10\n\
        two,\"MULTIPOLYGON (((6.5 53.2, 6.51 53.2, 6.51 53.21, 6.5 53.2)), ((6.6 53.2, 6.61 53.2, 6.61 53.21, 6.6 53.2)))\",5\n\
        pt,SRID=4326;POINT Z (6.57 53.22 4.5),1\n\
        mp,\"MULTIPOINT ((6.5 53.2), (6.6 53.3))\",2\n\
        mp2,MULTIPOINT (6.5 53.2),3\n";
    let features = csv_features(text, &ReadOptions::default()).unwrap();
    let Geometry::Polygons(square) = &features[0].geometry else {
        panic!()
    };
    assert_eq!((square.len(), square[0].holes.len()), (1, 1));
    assert!(matches!(&features[1].geometry, Geometry::Polygons(parts) if parts.len() == 2));
    assert_eq!(features[2].geometry, Geometry::Points(vec![[6.57, 53.22]]));
    assert_eq!(
        features[3].geometry,
        Geometry::Points(vec![[6.5, 53.2], [6.6, 53.3]])
    );
    assert_eq!(features[4].geometry, Geometry::Points(vec![[6.5, 53.2]]));
    assert_eq!(features[0].properties["name"], json!("square"));
    assert!(
        matches!(parse_wkt("POLYGON EMPTY").unwrap(), Geometry::Polygons(parts) if parts.is_empty())
    );
}

#[test]
fn rejects_bad_input() {
    for wkt in [
        "POLYGON ((6 53, 7 53",
        "CIRCLE (1 2)",
        "POINT (a b)",
        "POINT (1 2) x",
        "",
    ] {
        assert!(parse_wkt(wkt).is_err(), "{wkt}");
    }
    assert!(parse_wkb(&[1, 1, 0, 0]).is_err());
    assert!(parse_wkb(&[9, 1, 0, 0, 0]).is_err());
    let missing = csv_features("name,value\na,1\n", &ReadOptions::default()).unwrap_err();
    assert!(format!("{missing:#}").contains("longitude and latitude"));
    let explicit = ReadOptions {
        lon_column: Some("east".into()),
        ..ReadOptions::default()
    };
    assert!(csv_features("lon,lat\n1,2\n", &explicit).is_err());
    let text = csv_features("lon,lat\nsix,53\n", &ReadOptions::default()).unwrap_err();
    assert!(format!("{text:#}").contains("line 2"));
    let features = census_features();
    let error = distribute(
        &features,
        &DistributeOptions {
            value_column: Some("pop"),
            ..DistributeOptions::default()
        },
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("no feature has the value column 'pop'"));
    let mut words = features.clone();
    words[0]
        .properties
        .insert("population".into(), json!("many"));
    assert!(feature_values(&words, Some("population")).is_err());
    assert!(geojson_features(&json!({"features": []}), &ReadOptions::default()).is_err());
    let bad_geometry = json!({"type": "Feature", "properties": {},
        "geometry": {"type": "Polygon", "coordinates": [[[6.5], [6.6, 53.0]]]}});
    assert!(geojson_features(&bad_geometry, &ReadOptions::default()).is_err());
    assert!(SourceFormat::detect(std::path::Path::new("zones.shp")).is_err());
    assert!(parse_named_number("residential").is_err());
    assert!("volume".parse::<CellMeasure>().is_err());
}

#[test]
fn projected_coordinates_need_a_crs() {
    let dir = TempDir::new("crs");
    let path = dir.join("rd.csv");
    // The Martinitoren in Groningen in Rijksdriehoek coordinates.
    std::fs::write(
        &path,
        "id,x,y,people\nmartini,233_883,582_065,3\n".replace('_', ""),
    )
    .unwrap();
    let error = read_features(&path, &ReadOptions::default()).unwrap_err();
    assert!(format!("{error:#}").contains("--crs"));
    let options = ReadOptions {
        crs: Some("EPSG:28992".into()),
        ..ReadOptions::default()
    };
    let features = read_features(&path, &options).unwrap();
    let [lon, lat] = features[0].geometry.representative_point().unwrap();
    assert!(
        (lon - 6.5682).abs() < 0.001 && (lat - 53.2194).abs() < 0.001,
        "{lon} {lat}"
    );
}

fn wkb_polygon(ring: &[[f64; 2]]) -> Vec<u8> {
    let mut bytes = vec![1];
    bytes.extend_from_slice(&3_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u32.to_le_bytes());
    bytes.extend_from_slice(&(ring.len() as u32).to_le_bytes());
    for value in ring.iter().flatten() {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

#[test]
fn reads_a_projected_geopackage() {
    let dir = TempDir::new("gpkg");
    let path = dir.join("buurten.gpkg");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE gpkg_spatial_ref_sys (srs_name TEXT, srs_id INTEGER PRIMARY KEY,
                organization TEXT, organization_coordsys_id INTEGER, definition TEXT);
             INSERT INTO gpkg_spatial_ref_sys VALUES ('Amersfoort / RD New', 28992, 'EPSG', 28992, '');
             CREATE TABLE gpkg_geometry_columns (table_name TEXT, column_name TEXT,
                geometry_type_name TEXT, srs_id INTEGER, z INTEGER, m INTEGER);
             INSERT INTO gpkg_geometry_columns VALUES ('buurten', 'geom', 'POLYGON', 28992, 0, 0);
             CREATE TABLE buurten (fid INTEGER PRIMARY KEY, geom BLOB, buurtcode TEXT, inwoners INTEGER);",
        )
        .unwrap();
    // A 500 m square around the Martinitoren, with an XY envelope.
    let ring = [
        [233_600.0, 581_800.0],
        [234_100.0, 581_800.0],
        [234_100.0, 582_300.0],
        [233_600.0, 582_300.0],
        [233_600.0, 581_800.0],
    ];
    let mut blob = b"GP\0\x03".to_vec();
    blob.extend_from_slice(&28992_i32.to_le_bytes());
    for value in [233_600.0_f64, 234_100.0, 581_800.0, 582_300.0] {
        blob.extend_from_slice(&value.to_le_bytes());
    }
    blob.extend(wkb_polygon(&ring));
    connection
        .execute(
            "INSERT INTO buurten (geom, buurtcode, inwoners) VALUES (?1, 'BU00140000', 2400)",
            rusqlite::params![blob],
        )
        .unwrap();
    drop(connection);
    let features = read_features(
        &path,
        &ReadOptions {
            id_column: Some("buurtcode".into()),
            ..ReadOptions::default()
        },
    )
    .unwrap();
    assert_eq!(features.len(), 1);
    assert_eq!(features[0].id, "BU00140000");
    let area = features[0].geometry.area_m2();
    assert!((area - 250_000.0).abs() < 2_500.0, "{area}");
    let [lon, lat] = features[0].geometry.representative_point().unwrap();
    assert!((lon - 6.568).abs() < 0.003 && (lat - 53.219).abs() < 0.003);
    let wrong = ReadOptions {
        table: Some("wijken".into()),
        ..ReadOptions::default()
    };
    let error = read_features(&path, &wrong).unwrap_err();
    assert!(format!("{error:#}").contains("the tables are buurten"));
}

#[test]
fn extracts_overture_buildings_and_places() {
    use arrow_array::{ArrayRef, BinaryArray, Int32Array, RecordBatch, StringArray};
    let dir = TempDir::new("overture");
    let buildings = dir.join("theme=buildings/type=building");
    std::fs::create_dir_all(&buildings).unwrap();
    let square = |x: f64, side: f64| {
        let lon = |dx: f64| 6.56 + x + dx / 66_700.0;
        let lat = |dy: f64| 53.21 + dy / 111_195.0;
        wkb_polygon(&[
            [lon(0.0), lat(0.0)],
            [lon(side), lat(0.0)],
            [lon(side), lat(side)],
            [lon(0.0), lat(side)],
            [lon(0.0), lat(0.0)],
        ])
    };
    let geometries = [square(0.0, 10.0), square(0.01, 20.0), square(0.02, 10.0)];
    let batch = RecordBatch::try_from_iter([
        (
            "id",
            Arc::new(StringArray::from(vec!["b1", "b2", "b3"])) as ArrayRef,
        ),
        (
            "class",
            Arc::new(StringArray::from(vec![
                Some("house"),
                Some("apartments"),
                None,
            ])) as ArrayRef,
        ),
        (
            "num_floors",
            Arc::new(Int32Array::from(vec![Some(2), Some(5), None])) as ArrayRef,
        ),
        (
            "geometry",
            Arc::new(BinaryArray::from_iter_values(geometries.iter())) as ArrayRef,
        ),
    ])
    .unwrap();
    let file = std::fs::File::create(buildings.join("part-0.parquet")).unwrap();
    let mut writer = parquet::arrow::ArrowWriter::try_new(file, batch.schema(), None).unwrap();
    writer.write(&batch).unwrap();
    writer.close().unwrap();

    let layers = [Preset::Residential.spec(), Preset::Activity.spec()];
    let (extracted, report) = extract(
        dir.join("theme=buildings").as_path(),
        &layers,
        &ExtractOptions::default(),
    )
    .unwrap();
    assert_eq!(report.source_features, 3);
    let weights = extracted
        .iter()
        .map(|feature| (feature.id.as_str(), feature.layer, feature.weight.round()))
        .collect::<Vec<_>>();
    // 100 m2 x 2, 400 m2 x 5, and an unclassified 100 m2 building at half.
    assert_eq!(weights.len(), 3, "{weights:?}");
    assert_eq!((weights[0].0, weights[0].1), ("overture:b1", 0));
    assert!((weights[0].2 - 200.0).abs() <= 2.0);
    assert!((weights[1].2 - 2000.0).abs() <= 20.0);
    assert!((weights[2].2 - 50.0).abs() <= 1.0);
}

#[test]
fn zones_match_the_cost_model_and_scenario_shapes() {
    let features = census_features();
    let mut fields = Map::new();
    fields.insert("cost_factor".into(), json!(1.5));
    let zones = polygon_zones(&features, ZoneTarget::CostModel, &fields);
    assert_eq!(zones.len(), 5, "BU02 has two parts");
    for zone in &zones {
        let parsed: netweevil_query::CostZone = serde_json::from_value(zone.clone()).unwrap();
        assert_eq!(parsed.cost_factor, 1.5);
    }
    assert_eq!(zones[1]["id"], json!("BU02#0"));
    let effect = json!({"kind": "speed_factor", "factor": 0.5});
    let zones = polygon_zones(
        &features,
        ZoneTarget::Simulation,
        effect.as_object().unwrap(),
    );
    for zone in &zones {
        let parsed: netweevil_simulate::ZoneConfig = serde_json::from_value(zone.clone()).unwrap();
        parsed.validate().unwrap();
    }
    let cells = [(
        netweevil_h3::cell_at(6.56, 53.21, Resolution::Nine).unwrap(),
        0.8,
    )];
    let zone = cell_zone("parks", &cells, ZoneTarget::CostModel, &fields);
    let parsed: netweevil_query::CostZone = serde_json::from_value(zone).unwrap();
    assert_eq!(parsed.cells.len(), 1);
    let zone = cell_zone(
        "parks",
        &cells,
        ZoneTarget::Simulation,
        effect.as_object().unwrap(),
    );
    let parsed: netweevil_simulate::ZoneConfig = serde_json::from_value(zone).unwrap();
    parsed.validate().unwrap();
}

#[test]
fn writes_point_and_cell_tables() {
    let dir = TempDir::new("write");
    let mut properties = Map::new();
    properties.insert("class".into(), json!("house"));
    let points = vec![WeightedPoint {
        id: "way/1".into(),
        lon: 6.56,
        lat: 53.21,
        weight: 200.0,
        properties,
    }];
    let csv = write::points_csv(&points).unwrap();
    assert_eq!(
        csv,
        "id,lon,lat,weight,class\nway/1,6.5600000,53.2100000,200,house\n"
    );
    let path = dir.join("points.json");
    write::write_points(&path, &points).unwrap();
    let parsed: Vec<netweevil_simulate::WeightedPoint> =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(parsed[0].weight, 200.0);
    let cell = netweevil_h3::cell_at(6.56, 53.21, Resolution::Nine).unwrap();
    let path = dir.join("cells.json");
    write::write_cells(&path, &["residential".into()], &[(cell, vec![Some(7.0)])]).unwrap();
    let cells: Vec<netweevil_h3::WeightedCell> =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(cells[0].weight, 7.0);
    let path = dir.join("cells.csv");
    write::write_cells(&path, &["residential".into()], &[(cell, vec![Some(7.0)])]).unwrap();
    let table = netweevil_h3::read_cells_csv(
        &std::fs::read_to_string(&path).unwrap(),
        Some("residential"),
    )
    .unwrap();
    assert_eq!(table[0].weight, 7.0);
    assert!(write::write_points(&dir.join("points.xlsx"), &points).is_err());
}

#[test]
fn json_points_keep_the_distributed_weight() {
    let properties = json!({"id": "x", "weight": 3, "class": "house"});
    let point = WeightedPoint {
        id: "a".into(),
        lon: 6.5,
        lat: 53.2,
        weight: 675.0,
        properties: properties.as_object().unwrap().clone(),
    };
    assert_eq!(
        serde_json::to_string(&point).unwrap(),
        r#"{"id":"a","lon":6.5,"lat":53.2,"weight":675.0,"class":"house"}"#
    );
}

fn wkb_point(point: [f64; 2]) -> Vec<u8> {
    let mut bytes = vec![1];
    bytes.extend_from_slice(&1_u32.to_le_bytes());
    for value in point {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn wkb_line(line: &[[f64; 2]]) -> Vec<u8> {
    let mut bytes = vec![1];
    bytes.extend_from_slice(&2_u32.to_le_bytes());
    bytes.extend_from_slice(&(line.len() as u32).to_le_bytes());
    for value in line.iter().flatten() {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

/// A GeoPackage geometry without an envelope.
fn gpkg_blob(srs: i32, wkb: Vec<u8>) -> Vec<u8> {
    let mut blob = b"GP\0\x01".to_vec();
    blob.extend_from_slice(&srs.to_le_bytes());
    blob.extend(wkb);
    blob
}

/// A GeoPackage with stops in RD New and trips as WGS84 lines.
fn stops_and_trips(path: &std::path::Path) {
    let connection = rusqlite::Connection::open(path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE gpkg_spatial_ref_sys (srs_name TEXT, srs_id INTEGER PRIMARY KEY,
                organization TEXT, organization_coordsys_id INTEGER, definition TEXT);
             INSERT INTO gpkg_spatial_ref_sys VALUES ('Amersfoort / RD New', 28992, 'EPSG', 28992, '');
             INSERT INTO gpkg_spatial_ref_sys VALUES ('WGS 84', 4326, 'EPSG', 4326, '');
             CREATE TABLE gpkg_geometry_columns (table_name TEXT, column_name TEXT,
                geometry_type_name TEXT, srs_id INTEGER, z INTEGER, m INTEGER);
             INSERT INTO gpkg_geometry_columns VALUES ('stops', 'geom', 'POINT', 28992, 0, 0);
             INSERT INTO gpkg_geometry_columns VALUES ('trips', 'geom', 'LINESTRING', 4326, 0, 0);
             CREATE TABLE stops (fid INTEGER PRIMARY KEY, geom BLOB, name TEXT, zone INTEGER);
             CREATE TABLE trips (fid INTEGER PRIMARY KEY, geom BLOB, purpose TEXT);",
        )
        .unwrap();
    for (name, point) in [
        ("grote markt", [233_900.0, 582_000.0]),
        ("station", [233_600.0, 581_200.0]),
    ] {
        connection
            .execute(
                "INSERT INTO stops (geom, name, zone) VALUES (?1, ?2, 1)",
                rusqlite::params![gpkg_blob(28992, wkb_point(point)), name],
            )
            .unwrap();
    }
    let trip = [[6.55, 53.21], [6.56, 53.215], [6.57, 53.22]];
    connection
        .execute(
            "INSERT INTO trips (geom, purpose) VALUES (?1, 'work')",
            rusqlite::params![gpkg_blob(4326, wkb_line(&trip))],
        )
        .unwrap();
}

#[test]
fn analysis_points_come_from_a_layer_of_a_geopackage() {
    let dir = TempDir::new("points");
    let path = dir.join("city.gpkg");
    stops_and_trips(&path);

    let several = read_points(&path, &ReadOptions::default()).unwrap_err();
    assert!(
        format!("{several:#}").contains("several feature tables (stops, trips)"),
        "{several:#}"
    );
    let options = ReadOptions {
        table: Some("stops".into()),
        id_column: Some("name".into()),
        ..ReadOptions::default()
    };
    let file = read_points(&path, &options).unwrap();
    assert_eq!(file.format.name(), "geopackage");
    assert!(file.warnings.is_empty(), "{:?}", file.warnings);
    let ids = file.points.iter().map(|point| point.id.as_str());
    assert_eq!(ids.collect::<Vec<_>>(), ["grote markt", "station"]);
    // RD New became WGS84, and the other attributes stay.
    let first = &file.points[0];
    assert!((first.lon - 6.567).abs() < 0.01 && (first.lat - 53.219).abs() < 0.01);
    assert_eq!(first.properties["zone"], json!(1));

    // Without an id column the ids are the fids.
    let by_fid = ReadOptions {
        table: Some("stops".into()),
        ..ReadOptions::default()
    };
    assert_eq!(read_points(&path, &by_fid).unwrap().points[1].id, "2");

    // A line gives one pair, from its first to its last vertex.
    let trips = ReadOptions {
        table: Some("trips".into()),
        ..ReadOptions::default()
    };
    let pairs = read_pairs(&path, &trips).unwrap();
    assert_eq!(pairs.pairs.len(), 1);
    assert_eq!(pairs.pairs[0].origin, [6.55, 53.21]);
    assert_eq!(pairs.pairs[0].destination, [6.57, 53.22]);
    assert_eq!(pairs.pairs[0].properties["purpose"], json!("work"));
    // Points are not pairs.
    let error = read_pairs(&path, &by_fid).unwrap_err();
    assert!(
        format!("{error:#}").contains("no line features"),
        "{error:#}"
    );
}

#[test]
fn features_that_are_not_points_give_one_point_and_a_warning() {
    let dir = TempDir::new("mixed");
    let path = dir.join("mixed.geojson");
    let document = json!({"type": "FeatureCollection", "features": [
        {"type": "Feature", "properties": {"name": "a"},
         "geometry": {"type": "Point", "coordinates": [6.5, 53.2]}},
        {"type": "Feature", "properties": {"name": "a"},
         "geometry": {"type": "MultiPoint", "coordinates": [[6.6, 53.2], [6.7, 53.2]]}},
        {"type": "Feature", "properties": {"name": "square"},
         "geometry": {"type": "Polygon", "coordinates":
            [[[6.0, 53.0], [6.2, 53.0], [6.2, 53.2], [6.0, 53.2], [6.0, 53.0]]]}},
        {"type": "Feature", "properties": {"name": "road"},
         "geometry": {"type": "LineString", "coordinates": [[6.0, 53.0], [6.2, 53.2]]}},
        {"type": "Feature", "properties": {"name": "nowhere"}, "geometry": null}
    ]});
    std::fs::write(&path, document.to_string()).unwrap();
    let options = ReadOptions {
        id_column: Some("name".into()),
        ..ReadOptions::default()
    };
    let file = read_points(&path, &options).unwrap();
    let ids = file.points.iter().map(|point| point.id.as_str());
    assert_eq!(ids.collect::<Vec<_>>(), ["a", "a", "a:2", "square", "road"]);
    let square = &file.points[3];
    assert!(close(square.lon, 6.1) && close(square.lat, 53.1));
    let road = &file.points[4];
    assert!(close(road.lon, 6.1) && close(road.lat, 53.1));
    assert_eq!(
        file.warnings,
        [
            "1 polygon was reduced to its centroid",
            "1 line was reduced to the mean of its vertices",
            "1 multipoint gave one point for each part",
            "1 feature has an id that an earlier one has (for example 'a'); \
             name an attribute with unique values as the id column",
        ]
    );

    let empty = dir.join("empty.geojson");
    std::fs::write(&empty, r#"{"type":"FeatureCollection","features":[]}"#).unwrap();
    assert!(read_points(&empty, &ReadOptions::default()).is_err());
    let shapefile = read_points(&dir.join("stops.shp"), &ReadOptions::default()).unwrap_err();
    assert!(format!("{shapefile:#}").contains("ogr2ogr"));
}
