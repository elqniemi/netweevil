//! Everything runs against a server on the local machine and made-up feeds.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Cursor, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use netweevil_feeds::*;
use netweevil_fetch::RetryPolicy;
use netweevil_persist::{WorkspacePaths, write_json};
use netweevil_transit::{TransitFeedDownloadSource, TransitTransferTableManifest};

use super::*;

type Headers = HashMap<String, String>;

struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
    /// Close the connection after this many bytes of the body.
    cut: Option<usize>,
}

fn reply(status: u16, body: impl Into<Vec<u8>>) -> Reply {
    Reply {
        status,
        headers: Vec::new(),
        body: body.into(),
        cut: None,
    }
}

impl Reply {
    fn with(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

type Handler = Box<dyn Fn(&str, &Headers) -> Reply + Send + Sync>;

struct Server {
    port: u16,
    log: Arc<Mutex<Vec<(String, Headers)>>>,
}

impl Server {
    fn start(handler: Handler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::clone(&log);
        let handler = Arc::new(handler);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (handler, log) = (Arc::clone(&handler), Arc::clone(&shared));
                std::thread::spawn(move || serve(stream, &handler, &log));
            }
        });
        Self { port, log }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn requests(&self) -> Vec<(String, Headers)> {
        self.log.lock().unwrap().clone()
    }
}

fn serve(mut stream: TcpStream, handler: &Handler, log: &Mutex<Vec<(String, Headers)>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut words = line.split_whitespace();
    let is_head = words.next() == Some("HEAD");
    let path = words.next().unwrap_or("/").to_string();
    let mut headers = Headers::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let Some((name, value)) = line.trim().split_once(':') else {
            break;
        };
        headers.insert(name.to_ascii_lowercase(), value.trim().to_string());
    }
    log.lock().unwrap().push((path.clone(), headers.clone()));
    let reply = handler(&path, &headers);
    let mut head = format!(
        "HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n",
        reply.status,
        reply.body.len()
    );
    for (name, value) in &reply.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    if !is_head {
        let body = &reply.body[..reply.cut.unwrap_or(reply.body.len())];
        let _ = stream.write_all(body);
    }
}

/// A workspace that goes with the test.
struct Workspace(WorkspacePaths);

impl std::ops::Deref for Workspace {
    type Target = WorkspacePaths;

    fn deref(&self) -> &WorkspacePaths {
        &self.0
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0.root);
    }
}

fn workspace(name: &str) -> Workspace {
    let root =
        std::env::temp_dir().join(format!("netweevil-feedstore-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    Workspace(WorkspacePaths::discover(root).unwrap())
}

fn store(paths: &WorkspacePaths) -> FeedStore {
    FeedStore::online(paths)
        .with_credentials(Credentials::default())
        .with_retries(RetryPolicy {
            attempts: 3,
            first_wait: Duration::from_millis(1),
            max_wait: Duration::from_millis(50),
        })
}

fn options(paths: &WorkspacePaths) -> FetchOptions {
    FetchOptions {
        out_dir: paths.root.join("datasets"),
        mirror: false,
        force: false,
        progress: false,
    }
}

fn zip_of(files: &[(&str, &str)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, text) in files {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(text.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// Two agencies with one trip each, every day of 2030.
fn gtfs(stops: &[&str]) -> Vec<u8> {
    let mut stop_rows = "stop_id,stop_name,stop_lat,stop_lon\n".to_string();
    for (index, stop) in stops.iter().enumerate() {
        stop_rows.push_str(&format!("{stop},{stop},60.{index},24.0\n"));
    }
    let times = format!(
        "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
         T1,08:00:00,08:00:00,{0},1\nT1,08:10:00,08:10:00,{1},2\n\
         T2,09:00:00,09:00:00,{0},1\nT2,09:10:00,09:10:00,{1},2\n",
        stops[0], stops[1]
    );
    zip_of(&[
        (
            "agency.txt",
            "agency_id,agency_name,agency_url,agency_timezone\nA,City,https://a.test,UTC\nB,Coach,https://b.test,UTC\n",
        ),
        ("stops.txt", &stop_rows),
        (
            "routes.txt",
            "route_id,agency_id,route_short_name,route_long_name,route_type\nR1,A,1,One,3\nR2,B,2,Two,3\n",
        ),
        (
            "trips.txt",
            "route_id,service_id,trip_id,shape_id\nR1,S,T1,\nR2,S,T2,\n",
        ),
        (
            "calendar.txt",
            "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\nS,1,1,1,1,1,1,1,20300101,20301231\n",
        ),
        ("stop_times.txt", &times),
    ])
}

fn feed(id: &str, url: String) -> CatalogFeed {
    let (region, name) = id.split_once('/').unwrap();
    CatalogFeed {
        id: id.to_string(),
        region: region.to_string(),
        name: name.to_string(),
        endpoint: Endpoint {
            url: Some(url),
            ..Endpoint::default()
        },
        ..CatalogFeed::default()
    }
}

fn with_key(mut feed: CatalogFeed, place: AuthPlace, name: &str) -> CatalogFeed {
    feed.endpoint.auth = Some(FeedAuth {
        parts: vec![AuthPart {
            place,
            name: name.to_string(),
        }],
        info_url: Some("https://keys.example/signup".to_string()),
    });
    feed
}

fn catalog_of(feeds: Vec<CatalogFeed>) -> Catalog {
    Catalog {
        schema_version: CATALOG_SCHEMA_VERSION,
        revision: CatalogRevision {
            date: "2999-01-01".to_string(),
            ..CatalogRevision::default()
        },
        regions: vec![Region {
            code: "xx".to_string(),
            ..Region::default()
        }],
        feeds,
        diagnostics: Vec::new(),
    }
}

fn store_catalog(paths: &WorkspacePaths, catalog: &Catalog) {
    let path = paths.transit_catalog_dir.join("catalog.json.gz");
    std::fs::write(path, encode_catalog(catalog).unwrap()).unwrap();
}

fn files_of(directory: &Path) -> Vec<String> {
    let mut names = std::fs::read_dir(directory)
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn a_current_file_is_not_downloaded_again() {
    let body = gtfs(&["a", "b"]);
    let sent = body.clone();
    let server = Server::start(Box::new(move |_, headers| {
        if headers
            .get("if-none-match")
            .is_some_and(|tag| tag == "\"v1\"")
        {
            reply(304, "")
        } else {
            reply(200, sent.clone()).with("ETag", "\"v1\"")
        }
    }));
    let paths = workspace("current");
    let (store, options) = (store(&paths), options(&paths));
    let feed = feed("xx/city", server.url("/f.zip"));
    let first = store
        .fetch_feed(&feed, &CatalogRevision::default(), &options)
        .unwrap();
    assert_eq!(first.state, FetchState::Downloaded);
    assert_eq!(first.record.size_bytes, body.len() as u64);
    assert_eq!(files_of(&options.out_dir), ["xx_city.gtfs.zip"]);
    assert!(server.requests()[0].1["user-agent"].starts_with("netweevil/"));

    let second = store
        .fetch_feed(&feed, &CatalogRevision::default(), &options)
        .unwrap();
    assert_eq!(second.state, FetchState::Unchanged);
    assert_eq!(second.record.sha256, first.record.sha256);
    assert_eq!(second.record.downloaded_at, first.record.downloaded_at);

    // A pause of the catalogue saves the request.
    let mut slow = feed;
    slow.endpoint.min_interval_days = Some(2);
    let third = store
        .fetch_feed(&slow, &CatalogRevision::default(), &options)
        .unwrap();
    assert_eq!(third.state, FetchState::NotDue);
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn a_broken_transfer_continues_with_the_same_file() {
    let body = gtfs(&["a", "b"]);
    let sent = body.clone();
    let server = Server::start(Box::new(move |_, headers| {
        let range = headers
            .get("range")
            .and_then(|range| {
                range
                    .strip_prefix("bytes=")?
                    .strip_suffix('-')?
                    .parse::<usize>()
                    .ok()
            })
            .filter(|_| headers.get("if-range").is_some_and(|tag| tag == "\"v1\""));
        match range {
            Some(start) => reply(206, &sent[start..]).with("ETag", "\"v1\"").with(
                "Content-Range",
                format!("bytes {start}-{}/{}", sent.len() - 1, sent.len()),
            ),
            None => Reply {
                cut: Some(200),
                ..reply(200, sent.clone()).with("ETag", "\"v1\"")
            },
        }
    }));
    let paths = workspace("resume");
    let options = options(&paths);
    let fetched = store(&paths)
        .fetch_feed(
            &feed("xx/city", server.url("/f.zip")),
            &CatalogRevision::default(),
            &options,
        )
        .unwrap();
    assert_eq!(std::fs::read(&fetched.record.path).unwrap(), body);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].1["range"], "bytes=200-");
}

#[test]
fn a_bad_answer_keeps_the_old_file_and_the_mirror_needs_permission() {
    let (good, answer) = (gtfs(&["a", "b"]), Arc::new(Mutex::new(0)));
    let which = Arc::clone(&answer);
    let server = Server::start(Box::new(move |path, _| {
        if path.starts_with("/mirror/") {
            return reply(200, good.clone());
        }
        match *which.lock().unwrap() {
            0 => reply(200, good.clone()),
            1 => reply(200, "\n <!DOCTYPE html><html>Please log in</html>"),
            _ => reply(404, "gone"),
        }
    }));
    let paths = workspace("bad");
    let options = options(&paths);
    let store = store(&paths).with_sources(SourceUrls::default(), &server.url("/mirror/"));
    let mut feed = feed("xx/city", server.url("/f.zip"));
    feed.options.drop_agency_names = vec!["Coach".to_string()];
    let revision = CatalogRevision::default();
    let first = store.fetch_feed(&feed, &revision, &options).unwrap();

    *answer.lock().unwrap() = 1;
    let error = store.fetch_feed(&feed, &revision, &options).unwrap_err();
    assert!(format!("{error:#}").contains("web page"), "{error:#}");
    assert_eq!(files_of(&options.out_dir), ["xx_city.gtfs.zip"]);
    assert!(first.record.has_file());

    *answer.lock().unwrap() = 2;
    feed.mirror_file = Some("xx_city.gtfs.zip".to_string());
    let error = store.fetch_feed(&feed, &revision, &options).unwrap_err();
    let text = describe_failure(&feed, &error, false);
    assert!(
        text.contains("HTTP 404") && text.contains("mirror"),
        "{text}"
    );
    let allowed = FetchOptions {
        mirror: true,
        ..options
    };
    let mirrored = store.fetch_feed(&feed, &revision, &allowed).unwrap();
    assert_eq!(
        mirrored.record.source,
        TransitFeedDownloadSource::TransitousMirror
    );
    // The mirror has dropped the agency already.
    let import = FeedImport {
        service_start: Some("2030-05-06".to_string()),
        ..FeedImport::default()
    };
    let imported = store
        .import_feed(&feed, &mirrored.record, &import, None)
        .unwrap();
    assert_eq!(imported.manifest.trip_count, 2);
    assert!(imported.notes[0].contains("mirror"), "{:?}", imported.notes);
}

#[test]
fn a_key_stays_on_its_host_and_out_of_every_text() {
    let body = gtfs(&["a", "b"]);
    let other = Server::start(Box::new(move |_, _| reply(200, body.clone())));
    let target = format!("http://localhost:{}/file.zip", other.port);
    let server = Server::start(Box::new(move |path, headers| {
        if path.contains("query-s3cret") || headers.get("x-key").is_none_or(|key| key != "s3cret") {
            return reply(403, "no");
        }
        reply(302, "").with("Location", target.clone())
    }));
    let paths = workspace("keys");
    let options = options(&paths);
    let revision = CatalogRevision::default();
    let by_header = with_key(
        feed("xx/city", server.url("/f.zip")),
        AuthPlace::Header,
        "x-key",
    );

    let error = store(&paths)
        .fetch_feed(&by_header, &revision, &options)
        .unwrap_err();
    let text = error.to_string();
    assert!(
        text.contains("xx/city") && text.contains("https://keys.example/signup"),
        "{text}"
    );
    assert!(server.requests().is_empty());

    let mut keys = Credentials::default();
    keys.set("xx/city", None, "s3cret");
    keys.set("xx/query", None, "query-s3cret");
    let store = store(&paths).with_credentials(keys);
    store.fetch_feed(&by_header, &revision, &options).unwrap();
    assert!(!other.requests()[0].1.contains_key("x-key"));

    let by_query = with_key(
        feed("xx/query", server.url("/f.zip")),
        AuthPlace::Query,
        "key",
    );
    let error = store
        .fetch_feed(&by_query, &revision, &options)
        .unwrap_err();
    assert!(server.requests().last().unwrap().0.contains("query-s3cret"));
    assert!(
        !format!("{error:#} {error:?}").contains("s3cret"),
        "{error:?}"
    );

    // Nothing that was written has the key.
    fn search(directory: &Path) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path: PathBuf = entry.unwrap().path();
            if path.is_dir() {
                search(&path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                let found = bytes.windows(6).any(|part| part == b"s3cret");
                assert!(!found, "{}", path.display());
            }
        }
    }
    search(&paths.root);
}

#[test]
fn dangerous_and_incomplete_archives_are_refused() {
    let paths = workspace("zip");
    let check = |bytes: Vec<u8>, limits: &ZipLimits| {
        let path = paths.root.join("f.zip");
        std::fs::write(&path, bytes).unwrap();
        check_gtfs_zip(&path, limits)
    };
    let limits = ZipLimits::default();
    let refused = |files: &[(&str, &str)], limits: &ZipLimits| {
        format!("{:#}", check(zip_of(files), limits).unwrap_err())
    };
    assert!(refused(&[("../../etc/passwd", "x")], &limits).contains("unsafe path"));
    assert!(refused(&[("/stops.txt", "x")], &limits).contains("unsafe path"));
    assert!(refused(&[("C:\\stops.txt", "x")], &limits).contains("unsafe path"));
    assert!(refused(&[("readme.txt", "x")], &limits).contains("no stops.txt"));
    assert!(refused(&[("stops.txt", "x")], &limits).contains("agency.txt"));
    let zeros = "0".repeat(1 << 20);
    let small = ZipLimits {
        free_bytes: 1 << 10,
        ..limits
    };
    assert!(refused(&[("stops.txt", &zeros)], &small).contains("expands"));
    let few = ZipLimits {
        entries: 1,
        ..limits
    };
    assert!(refused(&[("a", "x"), ("b", "x")], &few).contains("entries"));

    let good = gtfs(&["a", "b"]);
    assert_eq!(check(good.clone(), &limits).unwrap(), "");
    let mut damaged = good.clone();
    damaged[60] ^= 0xff;
    assert!(check(damaged, &limits).is_err());
    assert!(check(good[..good.len() / 2].to_vec(), &limits).is_err());
}

#[test]
fn gzip_inner_archives_and_subdirectories_become_a_plain_feed() {
    // A zip in a zip, with the tables in a directory, sent as gzip.
    let mut archive = zip::ZipArchive::new(Cursor::new(gtfs(&["a", "b"]))).unwrap();
    let mut tables = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).unwrap();
        let mut text = String::new();
        std::io::Read::read_to_string(&mut entry, &mut text).unwrap();
        tables.push((format!("feed/{}", entry.name()), text));
    }
    let inner = zip_of(
        &tables
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect::<Vec<_>>(),
    );
    let mut outer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    outer
        .start_file("Inner.zip", zip::write::SimpleFileOptions::default())
        .unwrap();
    outer.write_all(&inner).unwrap();
    let outer = outer.finish().unwrap().into_inner();
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(&outer).unwrap();
    let body = gzip.finish().unwrap();
    let server = Server::start(Box::new(move |_, _| {
        reply(200, body.clone()).with("Content-Encoding", "gzip")
    }));
    let paths = workspace("inner");
    let mut feed = feed("xx/city", server.url("/f.zip"));
    feed.endpoint.inner_file = Some("Inner.zip".to_string());
    let store = store(&paths);
    let fetched = store
        .fetch_feed(&feed, &CatalogRevision::default(), &options(&paths))
        .unwrap();
    assert_eq!(
        check_gtfs_zip(Path::new(&fetched.record.path), &ZipLimits::default()).unwrap(),
        ""
    );
    assert_eq!(files_of(&paths.root.join("datasets")), ["xx_city.gtfs.zip"]);
}

#[test]
fn an_update_imports_again_with_the_saved_options_and_names_what_broke() {
    let body = Arc::new(Mutex::new(gtfs(&["a", "b", "c"])));
    let current = Arc::clone(&body);
    let server = Server::start(Box::new(move |_, _| {
        reply(200, current.lock().unwrap().clone())
    }));
    let paths = workspace("update");
    let store = store(&paths);
    let mut feed = feed("xx/city", server.url("/f.zip"));
    feed.options.drop_agency_names = vec!["Coach".to_string()];
    feed.options.not_applied = vec!["script `x.lua`: not run".to_string()];
    feed.license.spdx = Some("CC-BY-4.0".to_string());
    feed.license.attribution_text = Some("City Transit".to_string());
    let catalog = catalog_of(vec![feed]);
    let feed = &catalog.feeds[0];
    let options = options(&paths);
    let fetched = store.fetch_feed(feed, &catalog.revision, &options).unwrap();
    let import = FeedImport {
        name: Some("mine".to_string()),
        service_start: Some("2030-05-06".to_string()),
        service_days: Some(3),
        ..FeedImport::default()
    };
    let imported = store
        .import_feed(feed, &fetched.record, &import, None)
        .unwrap();
    let origin = imported.manifest.origin.as_ref().unwrap();
    assert_eq!(imported.manifest.trip_count, 1);
    assert_eq!(origin.applied_options, ["drop-agency-names: Coach"]);
    assert_eq!(origin.license, "CC-BY-4.0");
    assert_eq!(origin.attribution.as_deref(), Some("City Transit"));
    assert!(imported.notes.iter().any(|note| note.contains("x.lua")));

    // Stop bindings and a transfer table of the old feed.
    let bindings = paths.root.join("bindings.json");
    std::fs::write(
        &bindings,
        r#"{"schema_version":1,"bindings":[
            {"stop_id":"a","node":{"node_id":1}},
            {"stop_id":"b","node":{"node_id":2}}]}"#,
    )
    .unwrap();
    let mut manifest = imported.manifest.clone();
    manifest.stop_binding_source_path = Some(bindings.display().to_string());
    manifest.transfer_tables = vec![TransitTransferTableManifest {
        profile_id: "foot".to_string(),
        profile: serde_json::json!({}),
        dataset_id: "town".to_string(),
        path: "unused".to_string(),
        created_at: String::new(),
        transfer_count: 1,
        max_transfer_distance_m: 500.0,
    }];
    write_json(paths.transit_feeds_dir.join("mine.json"), &manifest).unwrap();

    let update = || store.update_feed(&catalog, "xx/city", &options, None, &|_| {});
    let (state, updated) = update().unwrap();
    assert_eq!(state, FetchState::Unchanged);
    assert!(updated[0].imported.is_none());

    *body.lock().unwrap() = gtfs(&["a", "d"]);
    let (state, updated) = update().unwrap();
    assert_eq!(state, FetchState::Downloaded);
    let again = updated[0].imported.as_ref().unwrap();
    assert_eq!(again.manifest.feed_id, "mine");
    assert_eq!(again.manifest.service_start_date, "2030-05-06");
    assert_eq!(again.manifest.service_days, 3);
    assert_eq!(again.manifest.bound_stop_count, 1);
    assert!(again.manifest.transfer_tables.is_empty());
    assert!(again.rebuild[0].contains("(b)"), "{:?}", again.rebuild);
    assert!(again.rebuild[1].contains("transfers build --feed mine --dataset town"));
}

#[test]
fn a_reference_imports_once_and_grows_its_window() {
    let body = gtfs(&["a", "b"]);
    let server = Server::start(Box::new(move |_, _| {
        reply(200, body.clone()).with("ETag", "\"v1\"")
    }));
    let paths = workspace("reference");
    store_catalog(
        &paths,
        &catalog_of(vec![
            feed("xx/city", server.url("/f.zip")),
            feed("xx/gone", "http://127.0.0.1:9/none.zip".to_string()),
        ]),
    );
    let online = store(&paths);
    let offline = FeedStore::offline(&paths);
    let at = |date: &str| ResolveOptions::at(date).unwrap();
    let quiet = |_: &str| {};

    assert_eq!(
        online
            .resolve_one("plain", &at("2030-05-06"), &quiet)
            .unwrap(),
        "plain"
    );
    let error = offline
        .resolve_one("catalog:xx/city", &at("2030-05-06"), &quiet)
        .unwrap_err();
    assert!(
        error.to_string().contains("transit fetch xx/city --import"),
        "{error:#}"
    );

    let id = online
        .resolve_one("catalog:xx/city", &at("2030-05-06T08:00:00"), &quiet)
        .unwrap();
    assert_eq!(id, "xx_city");
    let manifest = online.manifest(&id).unwrap();
    assert_eq!(manifest.service_start_date, "2030-05-05");
    assert_eq!(manifest.service_days, 8);

    // The stored feed has the day: no request, also offline.
    let asked = server.requests().len();
    offline
        .resolve_one("catalog:xx/city", &at("2030-05-10"), &quiet)
        .unwrap();
    assert_eq!(server.requests().len(), asked);
    // Another day joins the window; the file is there, so offline is enough.
    offline
        .resolve_one("catalog:xx/city", &at("2030-05-15"), &quiet)
        .unwrap();
    let manifest = online.manifest(&id).unwrap();
    assert_eq!(manifest.service_start_date, "2030-05-05");
    assert_eq!(manifest.service_days, 17);
    // A day far away moves it.
    offline
        .resolve_one("catalog:xx/city", &at("2030-09-01"), &quiet)
        .unwrap();
    assert_eq!(
        online.manifest(&id).unwrap().service_start_date,
        "2030-08-31"
    );

    // A region: one feed works and the other does not.
    let error = online
        .resolve_one("catalog:xx", &at("2030-09-01"), &quiet)
        .unwrap_err();
    assert!(error.to_string().contains("2 feeds"), "{error:#}");
    let all = online
        .resolve_all("catalog:xx", &at("2030-09-01"), &quiet)
        .unwrap();
    assert_eq!(all[0].1.as_ref().unwrap(), "xx_city");
    assert!(all[1].1.is_err());
}

fn archive(commit: &str, files: &[(&str, &str)]) -> Vec<u8> {
    let mut tar = Vec::new();
    let record = format!("comment={commit}\n");
    let record = format!("{} {record}", record.len() + 3);
    for (name, kind, body) in std::iter::once(("pax_global_header", b'g', record.as_str()))
        .chain(files.iter().map(|(name, body)| (*name, b'0', *body)))
    {
        let mut header = vec![0_u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[124..135].copy_from_slice(format!("{:011o}", body.len()).as_bytes());
        // Far in the future, so that the built-in catalogue is older.
        header[136..147].copy_from_slice(format!("{:011o}", 8_000_000_000_u64).as_bytes());
        header[156] = kind;
        header[257..262].copy_from_slice(b"ustar");
        header.extend_from_slice(body.as_bytes());
        header.resize(512 + body.len().div_ceil(512) * 512, 0);
        tar.extend(header);
    }
    tar.extend(vec![0_u8; 1024]);
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(&tar).unwrap();
    gzip.finish().unwrap()
}

#[test]
fn a_catalogue_update_is_atomic_and_conditional() {
    let region = r#"{"sources":[{"name":"one","type":"http","url":"https://x.example/1.zip"}]}"#;
    let broken = Arc::new(Mutex::new(false));
    let fails = Arc::clone(&broken);
    let server = Server::start(Box::new(move |path, headers| {
        if *fails.lock().unwrap() {
            return match path {
                "/list" => reply(200, "<html>"),
                _ => reply(200, "x"),
            };
        }
        if headers.contains_key("if-none-match") {
            return reply(304, "");
        }
        match path {
            "/list" => reply(200, archive("c0ffee", &[("r/feeds/xx.json", region)])),
            "/atlas" => reply(
                200,
                archive("abc123", &[("r/feeds/a.dmfr.json", "{\"feeds\":[]}")]),
            ),
            "/mdb" => reply(200, "id,data_type,status,urls.direct_download\n"),
            _ => reply(200, "[]"),
        }
        .with("ETag", "\"1\"")
    }));
    let paths = workspace("catalogue");
    // The old one is small, so the new one is not much smaller.
    store_catalog(
        &paths,
        &catalog_of(vec![feed("xx/old", "https://x.example/0.zip".to_string())]),
    );
    let store = store(&paths).with_sources(
        SourceUrls {
            transitous: server.url("/list"),
            atlas: server.url("/atlas"),
            mobility_database: server.url("/mdb"),
            licenses: server.url("/licenses"),
        },
        "",
    );
    let update = store.update_catalog().unwrap();
    assert!(update.changed);
    assert_eq!(update.added, ["xx/one"]);
    assert_eq!(update.removed, ["xx/old"]);
    let loaded = store.catalog().unwrap();
    assert!(loaded.updated);
    assert_eq!(loaded.catalog.revision.transitous, "c0ffee");

    assert!(!store.update_catalog().unwrap().changed);
    *broken.lock().unwrap() = true;
    assert!(store.update_catalog().is_err());
    assert!(store.catalog().unwrap().catalog.feed("xx/one").is_some());

    // A damaged file falls back to the built-in catalogue.
    std::fs::write(paths.transit_catalog_dir.join("catalog.json.gz"), "x").unwrap();
    let loaded = store.catalog().unwrap();
    assert!(!loaded.updated && loaded.note.is_some());
}

/// Live data of the catalogue: the details are imported for it, the user's
/// key is read when the source is asked, and no text has the key.
#[test]
fn a_catalogue_feed_brings_its_live_data_sources() {
    let body = gtfs(&["a", "b"]);
    let server = Server::start(Box::new(move |path, headers| match path {
        "/f.zip" => reply(200, body.clone()),
        "/alerts.pb" => reply(200, "alerts"),
        _ if path.contains("s3cret-key") => match headers.contains_key("x-client") {
            true => reply(200, "updates"),
            false => reply(400, ""),
        },
        _ => reply(403, ""),
    }));
    let live = |path: &str| RealtimeSource {
        endpoint: Endpoint {
            url: Some(server.url(path)),
            ..Endpoint::default()
        },
        ..RealtimeSource::default()
    };
    let mut city = feed("xx/city", server.url("/f.zip"));
    let mut updates = live("/trip-updates.pb");
    updates.endpoint.headers = vec![CatalogHeader {
        name: "X-Client".to_string(),
        value: "netweevil".to_string(),
    }];
    updates.endpoint.auth = with_key(feed("xx/key", String::new()), AuthPlace::Query, "key")
        .endpoint
        .auth;
    city.realtime = vec![updates, live("/alerts.pb"), live("/vehicle-positions.pb")];
    let paths = workspace("live");
    store_catalog(
        &paths,
        &catalog_of(vec![city.clone(), feed("xx/plain", server.url("/f.zip"))]),
    );
    let resolve = |id: &str| {
        let day = ResolveOptions::at("2030-05-06").unwrap();
        let id = store(&paths).resolve_one(id, &day, &|_| {}).unwrap();
        let manifest = store(&paths).manifest(&id).unwrap();
        let bundle = netweevil_transit::read_transit_bundle(&manifest.bundle_path).unwrap();
        (manifest, bundle.details.is_some())
    };
    let (manifest, details) = resolve("catalog:xx/city");
    assert!(details);
    assert!(!resolve("catalog:xx/plain").1);

    // The user's choice is kept for later imports.
    let record = store(&paths).download_record("xx/city").unwrap();
    let import = FeedImport {
        name: Some("small".to_string()),
        service_start: Some("2030-05-06".to_string()),
        realtime_details: Some(false),
        ..FeedImport::default()
    };
    let small = store(&paths)
        .import_feed(&city, &record, &import, None)
        .unwrap()
        .manifest;
    let saved = FeedStore::saved_import(&small).unwrap();
    assert_eq!(saved.realtime_details, Some(false));

    let sources = |store: FeedStore| {
        let mut found = store.realtime_sources([&manifest]).unwrap();
        assert_eq!(found.problems, Vec::<String>::new());
        found.sources.remove("xx_city").unwrap()
    };
    let known = netweevil_transit_network::realtime::Conditional::default();
    let without_key = sources(store(&paths));
    let labels = without_key.iter().map(|s| s.label()).collect::<Vec<_>>();
    assert_eq!(
        labels,
        [server.url("/trip-updates.pb"), server.url("/alerts.pb")]
    );
    assert!(without_key[1].fetch(&known).is_ok());
    let asked = server.requests().len();
    let error = format!("{:#}", without_key[0].fetch(&known).unwrap_err());
    assert!(
        error.contains("xx/city") && error.contains("https://keys.example/signup"),
        "{error}"
    );
    assert_eq!(server.requests().len(), asked);

    let with = |value: &str| {
        let mut keys = Credentials::default();
        keys.set("xx/city", None, value);
        sources(store(&paths).with_credentials(keys))
    };
    assert!(with("s3cret-key")[0].fetch(&known).is_ok());
    let refused = &with("wr0ng-key")[0];
    let error = format!(
        "{:#} {}",
        refused.fetch(&known).unwrap_err(),
        refused.label()
    );
    assert!(error.contains("403") && !error.contains("wr0ng"), "{error}");

    // An address that the user added takes the place of the catalogue's.
    let networks = netweevil_transit_network::NetworkStore::new(paths.transit_networks_dir());
    let mut own = netweevil_transit_network::RealtimeSources::default();
    let config = |path: &str| {
        netweevil_transit_network::realtime::RealtimeSourceConfig::new(server.url(path))
    };
    own.feeds.insert(
        "xx_city".to_string(),
        vec![config("/trip-updates.pb"), config("/own.pb?token=abcdefgh")],
    );
    networks.write_realtime_sources(&own).unwrap();
    let labels = sources(store(&paths))
        .iter()
        .map(|s| s.label())
        .collect::<Vec<_>>();
    let expected = ["/trip-updates.pb", "/own.pb", "/alerts.pb"].map(|path| server.url(path));
    assert_eq!(labels, expected);
    assert!(
        FeedStore::offline(&paths)
            .realtime_sources([&manifest])
            .is_err()
    );
}

#[test]
fn the_relay_asks_the_host_for_each_request_and_keeps_keys_on_their_host() {
    use crate::relay::{Relay, RelayAnswer, RelayBody, is_not_relayed};
    let paths = workspace("relay");
    let relay = Arc::new(Relay::default());
    let mut credentials = Credentials::default();
    credentials.set("xx/keyed", None, "s3cret-key-value");
    let store = FeedStore::new(&paths, Some(Arc::clone(&relay) as Arc<dyn HttpTransport>))
        .with_credentials(credentials)
        .with_retries(RetryPolicy {
            attempts: 1,
            ..RetryPolicy::default()
        });
    let feed = with_key(
        feed("xx/keyed", "https://feeds.example/f.zip".to_string()),
        AuthPlace::Header,
        "X-Key",
    );
    let revision = CatalogRevision::default();

    // Without an answer the download fails, and the request waits for the host.
    let error = store
        .fetch_feed(&feed, &revision, &options(&paths))
        .unwrap_err();
    assert!(is_not_relayed(&error), "{error:#}");
    let wanted = relay.take_wanted().unwrap();
    assert_eq!(wanted.url, "https://feeds.example/f.zip");
    let key = wanted.headers.iter().find(|h| h.name == "X-Key").unwrap();
    assert!(key.same_host_only && key.value == "s3cret-key-value");
    assert!(relay.take_wanted().is_none());

    // A redirect that the host did not follow goes back through the engine's
    // rules: the key does not follow it to another host.
    let moved = |location: &str| RelayAnswer {
        status: 302,
        headers: vec![("location".to_string(), location.to_string())],
        body: RelayBody::Bytes(Arc::from(&b""[..])),
    };
    relay.answer(&wanted.url, Ok(moved("https://cdn.example/f.zip")));
    let error = store
        .fetch_feed(&feed, &revision, &options(&paths))
        .unwrap_err();
    assert!(is_not_relayed(&error), "{error:#}");
    let next = relay.take_wanted().unwrap();
    assert_eq!(next.url, "https://cdn.example/f.zip");
    assert!(next.headers.iter().all(|header| header.name != "X-Key"));

    // The answer can be a file of the host; a failure of the host is an error without the key.
    let file = paths.root.join("answer.zip");
    std::fs::write(&file, gtfs(&["a", "b"])).unwrap();
    relay.answer(
        &next.url,
        Ok(RelayAnswer {
            status: 200,
            headers: vec![(
                "last-modified".to_string(),
                "Wed, 01 Jan 2030 00:00:00 GMT".to_string(),
            )],
            body: RelayBody::File(file),
        }),
    );
    let fetched = store
        .fetch_feed(&feed, &revision, &options(&paths))
        .unwrap();
    assert_eq!(fetched.state, FetchState::Downloaded);
    assert!(fetched.record.has_file());
    relay.clear();
    relay.answer(
        &wanted.url,
        Err("the browser could not reach feeds.example".to_string()),
    );
    let error = format!(
        "{:#}",
        store
            .fetch_feed(
                &feed,
                &revision,
                &FetchOptions {
                    force: true,
                    ..options(&paths)
                }
            )
            .unwrap_err()
    );
    assert!(
        error.contains("could not reach") && !error.contains("s3cret"),
        "{error}"
    );
}

#[test]
fn a_live_data_source_asks_the_host_through_the_relay() {
    use crate::relay::{Relay, RelayAnswer, RelayBody, is_not_relayed};
    use netweevil_transit_network::realtime::{
        Conditional, HttpSource, HttpSourceLimits, RealtimeSource, RealtimeSourceConfig,
        SourceResponse,
    };
    let relay = Arc::new(Relay::default());
    let config = RealtimeSourceConfig {
        url: "https://live.example/rt".to_string(),
        headers: Default::default(),
    };
    let source = HttpSource::new(
        &config,
        HttpSourceLimits::default(),
        Arc::clone(&relay) as Arc<dyn HttpTransport>,
    )
    .unwrap();
    // The first try names the request that the page must make; the error
    // says so under the context that the transport adds.
    let error = source.fetch(&Conditional::default()).err().unwrap();
    assert!(is_not_relayed(&error), "{error:#}");
    assert_eq!(relay.take_wanted().unwrap().url, "https://live.example/rt");
    relay.answer_next(Ok(RelayAnswer {
        status: 200,
        headers: Vec::new(),
        body: RelayBody::Bytes(Arc::from(&b"\x0a\x00"[..])),
    }));
    assert!(matches!(
        source.fetch(&Conditional::default()).unwrap(),
        SourceResponse::Data { .. }
    ));
}
