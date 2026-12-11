//! All source texts here are made up.

use std::collections::BTreeMap;
use std::io::Write;

use crate::*;

const REGION: &str = r#"{
  "maintainers": [{"name": "Somebody", "github": "somebody"}],
  "a-new-field": 1,
  "sources": [
    {"name": "city", "type": "transitland-atlas", "transitland-atlas-id": "f-city",
     "fix": true, "drop-agency-names": ["Other"], "drop-shapes": true, "script": "xx-city.lua"},
    {"name": "city", "type": "http", "spec": "gtfs-rt", "url": "https://live.example/city",
     "headers": {"x-key": "AGE-ENCRYPTED:c2VjcmV0"}},
    {"name": "rail", "type": "mobility-database", "mdb-id": 7,
     "http-options": {"headers": {"ApiKey": "11112222-3333-4444-5555-666677778888"}, "fetch-interval-days": 3}},
    {"name": "twice", "type": "http", "url": "https://a.example/skipped.zip", "skip": true, "skip-reason": "old"},
    {"name": "twice", "type": "http", "url": "https://a.example/active.zip#Inner.zip"},
    {"name": "twice", "type": "url", "spec": "gtfs-rt", "url": "https://a.example/live"},
    {"name": "hidden", "type": "http", "url": "AGE-ENCRYPTED:aGlkZGVu"},
    {"name": "bikes", "type": "http", "spec": "gbfs", "url": "https://bikes.example/gbfs.json"},
    {"name": "flex", "type": "http", "spec": "gtfs-flex", "url": "https://a.example/flex.zip"},
    {"name": "trains", "type": "http", "spec": "netex", "url": "https://a.example/netex.zip"},
    {"name": "gone", "type": "mobility-database", "mdb-id": "mdb-999"},
    "not an object"
  ]
}"#;

const ATLAS: &str = r#"{
  "feeds": [{"id": "f-city", "spec": "gtfs",
    "urls": {"static_current": "https://city.example/gtfs.zip"},
    "license": {"spdx_identifier": "CC-BY-4.0", "url": "https://city.example/terms"}}],
  "license_spdx_identifier": "CDLA-Permissive-1.0"
}"#;

const MOBILITY: &str = "id,data_type,entity_type,location.country_code,provider,status,static_reference,urls.direct_download,urls.authentication_type,urls.authentication_info,urls.api_key_parameter_name,urls.latest,urls.license,location.bounding_box.minimum_latitude,location.bounding_box.maximum_latitude,location.bounding_box.minimum_longitude,location.bounding_box.maximum_longitude\n\
mdb-7,gtfs,,XX,Rail Ltd,active,,https://rail.example/gtfs.zip,,,,,https://rail.example/licence,10,11,20,21\n";

const LICENSES: &str = r#"[{"filename": "xx_city.gtfs.zip", "human_name": "City",
  "region_name": "Exland", "publisher": {"name": "City Transit", "url": "https://city.example"},
  "attributions": [{"name": "Person", "url": "person@example.org"}]}]"#;

fn sources() -> SourceFiles {
    SourceFiles {
        regions: BTreeMap::from([
            ("xx.json".to_string(), REGION.to_string()),
            ("zz.json".to_string(), "{ not json".to_string()),
        ]),
        atlas: BTreeMap::from([("city.example.dmfr.json".to_string(), ATLAS.to_string())]),
        mobility_database: MOBILITY.to_string(),
        licenses: LICENSES.to_string(),
        revision: CatalogRevision::default(),
    }
}

fn catalog() -> Catalog {
    build_catalog(&sources()).unwrap()
}

#[test]
fn resolves_each_source_type_and_lists_other_kinds() {
    let catalog = catalog();
    let city = catalog.feed("xx/city").unwrap();
    assert_eq!(
        city.endpoint.url.as_deref(),
        Some("https://city.example/gtfs.zip")
    );
    assert_eq!(city.license.spdx.as_deref(), Some("CC-BY-4.0"));
    assert_eq!(city.options.drop_agency_names, ["Other"]);
    assert!(city.options.drop_shapes);
    // `fix` and `script` are named, not run.
    assert_eq!(city.options.not_applied.len(), 2);
    assert_eq!(city.mirror_file.as_deref(), Some("xx_city.gtfs.zip"));

    let rail = catalog.feed("xx/rail").unwrap();
    assert_eq!(
        rail.endpoint.url.as_deref(),
        Some("https://rail.example/gtfs.zip")
    );
    assert_eq!(rail.bbox, Some([20.0, 10.0, 21.0, 11.0]));
    assert_eq!(rail.endpoint.min_interval_days, Some(3));

    for (id, kind) in [
        ("xx/bikes", FeedKind::Gbfs),
        ("xx/flex", FeedKind::GtfsFlex),
        ("xx/trains", FeedKind::Netex),
    ] {
        let feed = catalog.feed(id).unwrap();
        assert_eq!(feed.kind, kind);
        assert!(
            feed.why_not_usable()
                .unwrap()
                .contains("not used for routing")
        );
    }
    // One bad file, one bad entry and one unknown record leave the rest.
    assert!(!catalog.feed("xx/gone").unwrap().is_usable());
    assert!(
        catalog
            .diagnostics
            .iter()
            .any(|d| d.at.starts_with("zz.json"))
    );
    assert!(catalog.diagnostics.len() >= 3, "{:?}", catalog.diagnostics);
}

#[test]
fn live_data_goes_to_the_active_timetable_of_the_same_name() {
    let catalog = catalog();
    let live = catalog.realtime_sources("xx/city");
    assert_eq!(live.len(), 1);
    assert_eq!(
        live[0].endpoint.auth.as_ref().unwrap().parts[0].name,
        "x-key"
    );
    let active = catalog.feed("xx/twice").unwrap();
    assert_eq!(
        active.endpoint.url.as_deref(),
        Some("https://a.example/active.zip")
    );
    assert_eq!(active.endpoint.inner_file.as_deref(), Some("Inner.zip"));
    assert_eq!(active.realtime.len(), 1);
    let skipped = catalog.feed("xx/twice~2").unwrap();
    assert_eq!(skipped.skip.as_deref(), Some("old"));
    assert!(skipped.realtime.is_empty());
}

#[test]
fn encrypted_and_published_keys_are_not_in_the_catalogue() {
    let catalog = catalog();
    let text = serde_json::to_string(&catalog).unwrap();
    assert!(!text.contains("AGE-ENCRYPTED"));
    assert!(!text.contains("11112222"));
    assert!(!text.contains("person@"));
    let none = Credentials::default();
    for (feed, part) in [("xx/rail", "ApiKey"), ("xx/hidden", "url")] {
        let endpoint = &catalog.feed(feed).unwrap().endpoint;
        let error = none.request_for(feed, endpoint).unwrap_err();
        let missing = error.downcast_ref::<MissingKey>().unwrap();
        assert_eq!(missing.parts, [part]);
        assert!(error.to_string().contains(&env_name(feed, None)));
    }
}

#[test]
fn keys_come_from_the_feed_or_host_table_and_stay_out_of_public_forms() {
    let catalog = catalog();
    let keys = Credentials::parse(
        "[\"host:rail.example\"]\nkey = \"host key\"\n[\"xx/hidden\"]\nkey = \"https://h.example/s3cret/f.zip\"\n",
    )
    .unwrap();
    let rail = keys
        .request_for("xx/rail", &catalog.feed("xx/rail").unwrap().endpoint)
        .unwrap();
    assert_eq!(
        rail.headers,
        [("ApiKey".to_string(), "host key".to_string())]
    );
    let hidden = keys
        .request_for("xx/hidden", &catalog.feed("xx/hidden").unwrap().endpoint)
        .unwrap();
    assert_eq!(hidden.url, "https://h.example/s3cret/f.zip");
    assert!(!hidden.public_url.contains("s3cret"));
    for text in [format!("{keys:?}"), format!("{rail:?}{hidden:?}")] {
        assert!(!text.contains("s3cret") && !text.contains("host key"));
    }

    // A query parameter is encoded and goes into the address only.
    let endpoint = Endpoint {
        url: Some("https://q.example/f?a=1".to_string()),
        auth: Some(FeedAuth {
            parts: vec![AuthPart {
                place: AuthPlace::Query,
                name: "key".to_string(),
            }],
            info_url: None,
        }),
        ..Endpoint::default()
    };
    let mut keys = Credentials::default();
    keys.set("xx/q", None, "a b&c");
    let ready = keys.request_for("xx/q", &endpoint).unwrap();
    assert_eq!(ready.url, "https://q.example/f?a=1&key=a%20b%26c");
    assert_eq!(ready.public_url, "https://q.example/f?a=1");
    // The text of a broken file is not in the error.
    let error = format!("{:#}", Credentials::parse("[x]\nkey = s3cret").unwrap_err());
    assert!(!error.contains("s3cret"), "{error}");
}

#[test]
fn keys_written_by_a_host_read_back_the_same() {
    let mut keys = Credentials::parse("[\"host:rail.example\"]\nkey = \"host key\"\n").unwrap();
    keys.set("xx/q", Some("X-Api-Key"), "a \"quoted\" value");
    keys.set("xx/other", None, "k2");
    let text = keys.to_toml();
    let again = Credentials::parse(&text).unwrap();
    assert_eq!(again.to_toml(), text);
    assert_eq!(
        again.feed_parts(),
        [
            ("xx/other".to_string(), vec!["key".to_string()]),
            ("xx/q".to_string(), vec!["x-api-key".to_string()]),
        ]
    );
    let mut again = again;
    assert!(again.remove("xx/q") && !again.remove("xx/q"));
    assert!(!again.to_toml().contains("quoted") && again.to_toml().contains("host key"));
}

#[cfg(unix)]
#[test]
fn a_credentials_file_that_others_can_read_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::temp_dir().join(format!("netweevil-credentials-{}", std::process::id()));
    std::fs::write(&path, "[\"xx/rail\"]\nkey = \"k\"\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    let error = Credentials::from_file(&path).unwrap_err().to_string();
    assert!(error.contains("chmod 600"), "{error}");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(Credentials::from_file(&path).is_ok());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn search_filters_and_reports_unknown_extents() {
    let catalog = catalog();
    let by_text = catalog.search(&FeedFilter {
        text: Some("CITY TRANSIT".to_string()),
        ..FeedFilter::default()
    });
    assert!(by_text.feeds.iter().any(|feed| feed.id == "xx/city"));
    let by_box = catalog.search(&FeedFilter {
        bbox: Some([20.5, 10.5, 30.0, 30.0]),
        usable: true,
        ..FeedFilter::default()
    });
    assert_eq!(by_box.feeds.len(), 1);
    assert!(by_box.unknown_extent.iter().any(|f| f.id == "xx/city"));
    let live = catalog.search(&FeedFilter {
        country: Some("xx".to_string()),
        realtime: true,
        ..FeedFilter::default()
    });
    assert_eq!(live.feeds.len(), 2);

    let region = catalog.region_feeds("XX", false).unwrap();
    let ids = region.iter().map(|feed| feed.id.as_str());
    assert_eq!(
        ids.collect::<Vec<_>>(),
        ["xx/city", "xx/rail", "xx/twice", "xx/hidden"]
    );
    assert!(catalog.region_feeds("yy", false).is_err());
    let error = catalog.require_feed("xx/citi").unwrap_err().to_string();
    assert!(error.contains("xx/city"), "{error}");
    assert_eq!(
        CatalogReference::parse("catalog:xx/city"),
        Some(CatalogReference::Feed("xx/city".to_string()))
    );
    assert_eq!(
        CatalogReference::parse("catalog:XX"),
        Some(CatalogReference::Region("xx".to_string()))
    );
    assert_eq!(CatalogReference::parse("city"), None);
}

#[test]
fn local_ids_stay_distinct() {
    assert_eq!(local_feed_id("fi/hsl"), "fi_hsl");
    assert_ne!(local_feed_id("pl/Gdańsk"), local_feed_id("pl/Gda?sk"));
}

#[test]
fn the_compressed_form_is_stable_and_checks_its_version() {
    let catalog = catalog();
    let bytes = encode_catalog(&catalog).unwrap();
    assert_eq!(bytes, encode_catalog(&self::catalog()).unwrap());
    assert_eq!(decode_catalog(&bytes).unwrap(), catalog);
    let other = Catalog {
        schema_version: CATALOG_SCHEMA_VERSION + 1,
        ..catalog
    };
    let error = decode_catalog(&encode_catalog(&other).unwrap()).unwrap_err();
    assert!(error.to_string().contains("schema version"));
    assert!(decode_catalog(&bytes[..bytes.len() / 2]).is_err());
}

#[test]
fn an_archive_gives_only_feed_files_and_its_commit() {
    fn entry(name: &str, kind: u8, body: &[u8]) -> Vec<u8> {
        let mut header = vec![0_u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[124..135].copy_from_slice(format!("{:011o}", body.len()).as_bytes());
        header[136..147].copy_from_slice(format!("{:011o}", 1_765_411_200).as_bytes());
        header[156] = kind;
        header[257..262].copy_from_slice(b"ustar");
        header.extend_from_slice(body);
        header.resize(512 + body.len().div_ceil(512) * 512, 0);
        header
    }
    let mut tar = entry("pax_global_header", b'g', b"19 comment=abcdef1\n");
    tar.extend(entry("repo/src/feeds.json", b'0', b"code"));
    tar.extend(entry("repo/feeds/xx.json", b'0', b"{}"));
    tar.extend(entry("repo/feeds/sub/yy.json", b'0', b"{}"));
    tar.extend(vec![0_u8; 1024]);
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(&tar).unwrap();
    let archive = read_feed_files(gzip.finish().unwrap().as_slice(), ".json").unwrap();
    assert_eq!(archive.commit.as_deref(), Some("abcdef1"));
    assert_eq!(archive.date.as_deref(), Some("2025-12-11"));
    assert_eq!(archive.files.keys().collect::<Vec<_>>(), ["xx.json"]);
}

#[cfg(feature = "snapshot")]
#[test]
fn the_embedded_catalogue_is_small_and_usable() {
    assert!(include_bytes!("../data/catalog.json.gz").len() < 1 << 20);
    let catalog = embedded_catalog().unwrap().unwrap();
    let hsl = catalog.feed("fi/hsl").unwrap();
    assert!(hsl.is_usable() && !hsl.realtime.is_empty());
    let mut ids = catalog.feeds.iter().map(|f| &f.id).collect::<Vec<_>>();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), catalog.feeds.len());
}
