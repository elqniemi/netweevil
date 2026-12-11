use super::*;

const SAMPLE_INDEX: &str = r#"{ "type": "FeatureCollection", "features": [
  { "type": "Feature", "properties": { "id": "europe", "name": "Europe",
    "urls": { "pbf": "https://download.geofabrik.de/europe-latest.osm.pbf" } } },
  { "type": "Feature", "properties": { "id": "netherlands", "parent": "europe",
    "iso3166-1:alpha2": [ "NL" ], "name": "Netherlands",
    "urls": { "pbf": "https://download.geofabrik.de/europe/netherlands-latest.osm.pbf",
              "shp": "https://download.geofabrik.de/europe/netherlands-latest-free.shp.zip" } } },
  { "type": "Feature", "properties": { "id": "finland", "parent": "europe", "name": "Finland",
    "urls": { "pbf": "https://download.geofabrik.de/europe/finland-latest.osm.pbf" } } },
  { "type": "Feature", "properties": { "id": "germany", "parent": "europe", "name": "Germany",
    "urls": { "pbf": "https://download.geofabrik.de/europe/germany-latest.osm.pbf" } } },
  { "type": "Feature", "properties": { "id": "berlin", "parent": "germany", "name": "Berlin",
    "urls": { "pbf": "https://download.geofabrik.de/europe/germany/berlin-latest.osm.pbf" } } },
  { "type": "Feature", "properties": { "id": "georgia", "parent": "europe", "name": "Georgia",
    "urls": { "pbf": "https://download.geofabrik.de/europe/georgia-latest.osm.pbf" } } },
  { "type": "Feature", "properties": { "id": "us/georgia", "parent": "north-america", "name": "Georgia",
    "urls": { "pbf": "https://download.geofabrik.de/north-america/us/georgia-latest.osm.pbf" } } },
  { "type": "Feature", "properties": { "id": "great-britain", "parent": "europe", "name": "Great Britain",
    "urls": { "pbf": "https://download.geofabrik.de/europe/great-britain-latest.osm.pbf" } } }
] }"#;

fn sample_regions() -> Vec<Region> {
    parse_index(SAMPLE_INDEX).expect("sample index parses")
}

#[test]
fn region_paths_resolve_without_the_index() {
    assert!(is_region_path("europe"));
    assert!(is_region_path("europe/netherlands"));
    assert!(is_region_path("europe/germany/berlin"));
    assert!(!is_region_path("netherlands"));
    assert!(!is_region_path("us/georgia"));
    assert_eq!(
        FetchTarget::from_region_path("europe/germany/berlin"),
        FetchTarget {
            url: "https://download.geofabrik.de/europe/germany/berlin-latest.osm.pbf".into(),
            dataset_name: "berlin".into(),
        }
    );
    assert_eq!(
        FetchTarget::from_region_path("europe").url,
        "https://download.geofabrik.de/europe-latest.osm.pbf"
    );
}

#[test]
fn region_names_resolve_through_the_index() {
    let regions = sample_regions();
    let target = resolve_region_name(&regions, "Netherlands").expect("netherlands");
    assert_eq!(
        target.url,
        "https://download.geofabrik.de/europe/netherlands-latest.osm.pbf"
    );
    assert_eq!(target.dataset_name, "netherlands");
    let target = resolve_region_name(&regions, "great britain").expect("by name");
    assert_eq!(target.dataset_name, "great-britain");
    let target = resolve_region_name(&regions, "us/georgia").expect("by id");
    assert_eq!(target.dataset_name, "georgia");
    assert!(target.url.contains("north-america/us/georgia"));
}

#[test]
fn ambiguous_and_unknown_regions_list_candidates() {
    let regions = sample_regions();
    let error = resolve_region_name(&regions, "georgia")
        .expect_err("ambiguous")
        .to_string();
    assert!(error.contains("ambiguous"), "{error}");
    assert!(error.contains("us/georgia"), "{error}");
    assert!(error.contains("georgia (Georgia, in europe)"), "{error}");

    let error = resolve_region_name(&regions, "netherland")
        .expect_err("unknown")
        .to_string();
    assert!(error.contains("closest matches: netherlands"), "{error}");
    let error = resolve_region_name(&regions, "finlnd")
        .expect_err("unknown")
        .to_string();
    assert!(error.contains("finland"), "{error}");
    let error = resolve_region_name(&regions, "zzzzzzzzzz")
        .expect_err("unknown")
        .to_string();
    assert_eq!(error, "unknown region 'zzzzzzzzzz'");
}

#[test]
fn list_filter_matches_id_or_name() {
    let regions = sample_regions();
    let ids = |filter: &str| {
        filter_regions(&regions, filter)
            .into_iter()
            .map(|region| region.id.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids("").len(), regions.len());
    assert_eq!(ids("GEOR"), ["georgia", "us/georgia"]);
    assert_eq!(ids("britain"), ["great-britain"]);
}

#[test]
fn file_and_dataset_names_derive_from_urls() {
    assert_eq!(
        file_name_from_url("https://example.org/x/monaco-latest.osm.pbf?a=1").unwrap(),
        "monaco-latest.osm.pbf"
    );
    assert!(file_name_from_url("ftp://example.org/a.osm.pbf").is_err());
    assert!(file_name_from_url("https://example.org/").is_err());
    assert_eq!(dataset_name_from_file("monaco-latest.osm.pbf"), "monaco");
    assert_eq!(
        dataset_name_from_file("planet-251110.osm.pbf"),
        "planet-251110"
    );
    assert_eq!(
        FetchTarget::from_url("https://example.org/a/b/city.osm.pbf")
            .unwrap()
            .dataset_name,
        "city"
    );
}
