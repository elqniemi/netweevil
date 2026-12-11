//! Feed catalogue downloads and live data for the browser app.
//!
//! The module cannot wait for the page's `fetch`, so the page makes each
//! request first and hands the answer over; the engine then runs the same
//! code as on a computer ([`netweevil_feedstore::relay`]). The operations:
//!
//! - `catalog_store`: the body is the catalogue file (`catalog.json.gz`); it
//!   is checked and written where every worker reads it. `catalog_stored`
//!   says whether one is there.
//! - `feed_wanted`: the next request that the download of a catalogue feed
//!   needs, or `done` when the file is there.
//! - `http_answer`: an answer of the page for an address. `http_clear`
//!   forgets the answers.
//! - `feed_keys`, `feed_key_parts`, `feed_key_set`, `feed_key_remove`: the
//!   user's keys, in a file of the browser's storage. Only the names of the parts come back.
//! - `live_start`, `live_due`, `live_deliver`, `live_release`: live data,
//!   polled by the page.
//!
//! A request goes back to the page with its keys, because the page is
//! where the user entered them; nothing here writes a key to a reply other
//! than that, to a log or to a file other than the credentials file.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use netweevil_feeds::{Credentials, decode_catalog};
use netweevil_feedstore::relay::{RelayAnswer, RelayBody, WantedRequest, is_not_relayed, relay};
use netweevil_feedstore::{FeedStore, FetchOptions};
use netweevil_persist::WorkspacePaths;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::OpError;

/// A body of JSON, a line break, and raw bytes.
fn split_framed(body: &[u8]) -> (&[u8], &[u8]) {
    match body.iter().position(|byte| *byte == b'\n') {
        Some(at) => (&body[..at], &body[at + 1..]),
        None => (body, &[]),
    }
}

fn parse<T: for<'de> Deserialize<'de>>(body: &[u8], what: &str) -> Result<T, OpError> {
    serde_json::from_slice(body)
        .map_err(|error| OpError::bad_request(format!("invalid {what} request: {error}")))
}

pub(crate) fn catalog_store(paths: &WorkspacePaths, body: &[u8]) -> Result<Value> {
    // A server may have sent the file with `Content-Encoding: gzip`, and the
    // browser expanded it.
    let bytes = if body.starts_with(&[0x1f, 0x8b]) {
        body.to_vec()
    } else {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        std::io::Write::write_all(&mut encoder, body)?;
        encoder.finish()?
    };
    let catalog = decode_catalog(&bytes).context("the catalogue file cannot be read")?;
    let store = FeedStore::offline(paths);
    let path = store.catalog_path();
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }
    std::fs::write(&path, &bytes).with_context(|| format!("writing {}", path.display()))?;
    Ok(json!({"feeds": catalog.feeds.len(), "date": catalog.revision.date}))
}

pub(crate) fn catalog_stored(paths: &WorkspacePaths) -> Value {
    let path = FeedStore::offline(paths).catalog_path();
    let size = std::fs::metadata(path).map(|meta| meta.len()).ok();
    json!({"stored": size.is_some(), "size_bytes": size})
}

#[derive(Deserialize)]
struct WantedFeed {
    feed: String,
    #[serde(default)]
    mirror: bool,
    #[serde(default)]
    force: bool,
}

/// The request for the page, with what the page may show of it.
fn describe(request: WantedRequest, public: &[Option<&str>]) -> Value {
    let open = public.iter().flatten().any(|url| *url == request.url);
    let host = request
        .url
        .split_once("://")
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
        .unwrap_or_default()
        .rsplit('@')
        .next()
        .unwrap_or_default()
        .to_owned();
    json!({
        "url": request.url,
        "head": request.head,
        "headers": request.headers,
        // The address holds a key: the page asks for `redirect: "error"`
        // and shows the host only.
        "keyed": !open,
        "public_url": if open { request.url.clone() } else { format!("{host} (address with your key)") },
        "host": host,
    })
}

pub(crate) fn feed_wanted(paths: &WorkspacePaths, body: &[u8]) -> Result<Value, OpError> {
    let wanted: WantedFeed = parse(body, "feed_wanted")?;
    let store = FeedStore::online(paths);
    let loaded = store.catalog()?;
    let id = wanted.feed.strip_prefix("catalog:").unwrap_or(&wanted.feed);
    let feed = loaded
        .catalog
        .require_feed(id)
        .map_err(|error| OpError::not_found(format!("{error:#}")))?;
    let options = FetchOptions {
        out_dir: store.files_dir(),
        mirror: wanted.mirror,
        force: wanted.force,
        progress: false,
    };
    let relay = relay();
    let _ = relay.take_wanted();
    let outcome = store.fetch_feed(feed, &loaded.catalog.revision, &options);
    let mirror = feed
        .mirror_file
        .as_deref()
        .map(|file| netweevil_feeds::mirror_url(netweevil_feeds::MIRROR_BASE_URL, file));
    match (outcome, relay.take_wanted()) {
        (Err(error), Some(request)) if is_not_relayed(&error) => Ok(json!({
            "done": false,
            "request": describe(request, &[feed.endpoint.url.as_deref(), mirror.as_deref()]),
        })),
        (Ok(fetched), _) => Ok(json!({
            "done": true,
            "state": fetched.state,
            "size_bytes": fetched.record.size_bytes,
        })),
        (Err(error), _) => Err(OpError::bad_request(format!("{error:#}"))),
    }
}

#[derive(Deserialize)]
struct Answer {
    /// Absent: the answer is for the next request.
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    status: u16,
    #[serde(default)]
    headers: Vec<(String, String)>,
    /// The body is this file of the uploads, not the bytes after the line.
    #[serde(default)]
    upload: Option<String>,
    /// The request failed in the page. The text has no address and no key.
    #[serde(default)]
    error: Option<String>,
}

fn answer_of(
    paths: &WorkspacePaths,
    answer: &Answer,
    bytes: &[u8],
) -> Result<Result<RelayAnswer, String>, OpError> {
    if let Some(error) = &answer.error {
        return Ok(Err(error.clone()));
    }
    let body = match &answer.upload {
        Some(name) => {
            if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
                return Err(OpError::bad_request(format!("'{name}' is not a file name")));
            }
            RelayBody::File(paths.uploads_dir.join(name))
        }
        None => RelayBody::Bytes(Arc::from(bytes)),
    };
    let wanted = [
        "etag",
        "last-modified",
        "retry-after",
        "content-range",
        "location",
    ];
    let headers = answer
        .headers
        .iter()
        .filter(|(name, _)| wanted.contains(&name.to_ascii_lowercase().as_str()))
        .cloned()
        .collect();
    Ok(Ok(RelayAnswer {
        status: answer.status,
        headers,
        body,
    }))
}

pub(crate) fn http_answer(paths: &WorkspacePaths, body: &[u8]) -> Result<Value, OpError> {
    let (head, bytes) = split_framed(body);
    let answer: Answer = parse(head, "http_answer")?;
    let outcome = answer_of(paths, &answer, bytes)?;
    match &answer.url {
        Some(url) => relay().answer(url, outcome),
        None => relay().answer_next(outcome),
    }
    Ok(json!({}))
}

pub(crate) fn http_clear() -> Value {
    relay().clear();
    json!({})
}

fn credentials_path(paths: &WorkspacePaths) -> std::path::PathBuf {
    FeedStore::offline(paths).credentials_path()
}

fn read_credentials(path: &Path) -> Result<Credentials> {
    if !path.exists() {
        return Ok(Credentials::default());
    }
    Credentials::from_file(path)
}

fn write_credentials(path: &Path, credentials: &Credentials) -> Result<()> {
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }
    std::fs::write(path, credentials.to_toml())
        .with_context(|| format!("writing {}", path.display()))
}

pub(crate) fn feed_keys(paths: &WorkspacePaths) -> Result<Value> {
    let credentials = read_credentials(&credentials_path(paths))?;
    let feeds = credentials
        .feed_parts()
        .into_iter()
        .map(|(catalog_id, parts)| json!({"catalog_id": catalog_id, "parts": parts}))
        .collect::<Vec<_>>();
    Ok(json!({"feeds": feeds}))
}

#[derive(Deserialize)]
struct KeyParts {
    catalog_id: String,
}

/// The parts of the key that a feed and its live data need, by name, and
/// whether the user gave each.
pub(crate) fn feed_key_parts(paths: &WorkspacePaths, body: &[u8]) -> Result<Value, OpError> {
    let request: KeyParts = parse(body, "feed_key_parts")?;
    let store = FeedStore::offline(paths);
    let loaded = store.catalog()?;
    let feed = loaded
        .catalog
        .require_feed(&request.catalog_id)
        .map_err(|error| OpError::not_found(format!("{error:#}")))?;
    let mut parts = Vec::<String>::new();
    let endpoints =
        std::iter::once(&feed.endpoint).chain(feed.realtime.iter().map(|source| &source.endpoint));
    for auth in endpoints.filter_map(|endpoint| endpoint.auth.as_ref()) {
        for part in &auth.parts {
            let name = part.name.to_ascii_lowercase();
            if !parts.contains(&name) {
                parts.push(name);
            }
        }
    }
    let credentials = read_credentials(&credentials_path(paths))?;
    let given = credentials
        .feed_parts()
        .into_iter()
        .find(|(catalog_id, _)| *catalog_id == feed.id)
        .map(|(_, parts)| parts)
        .unwrap_or_default();
    // One part can be stored as `key`, which the credentials file accepts too.
    let single = parts.len() == 1;
    let parts = parts
        .into_iter()
        .map(|name| {
            let saved = given.contains(&name) || (single && given.iter().any(|part| part == "key"));
            json!({"name": name, "saved": saved})
        })
        .collect::<Vec<_>>();
    Ok(json!({"catalog_id": feed.id, "parts": parts, "help": feed.key_help()}))
}

#[derive(Deserialize)]
struct KeySet {
    catalog_id: String,
    /// By part name; `key` for a feed with one part.
    values: BTreeMap<String, String>,
}

pub(crate) fn feed_key_set(paths: &WorkspacePaths, body: &[u8]) -> Result<Value, OpError> {
    let request: KeySet = parse(body, "feed_key_set")?;
    let path = credentials_path(paths);
    let mut credentials = read_credentials(&path)?;
    credentials.remove(&request.catalog_id);
    for (part, value) in &request.values {
        let value = value.trim();
        if value.chars().any(char::is_control) {
            return Err(OpError::bad_request(format!(
                "the value for `{part}` has a line break or another control character"
            )));
        }
        if !value.is_empty() {
            credentials.set(&request.catalog_id, Some(part), value);
        }
    }
    write_credentials(&path, &credentials)?;
    Ok(json!({"saved": true}))
}

#[derive(Deserialize)]
struct KeyRemove {
    catalog_id: String,
}

pub(crate) fn feed_key_remove(paths: &WorkspacePaths, body: &[u8]) -> Result<Value, OpError> {
    let request: KeyRemove = parse(body, "feed_key_remove")?;
    let path = credentials_path(paths);
    let mut credentials = read_credentials(&path)?;
    let removed = credentials.remove(&request.catalog_id);
    write_credentials(&path, &credentials)?;
    Ok(json!({"removed": removed}))
}

#[derive(Deserialize)]
struct LiveStart {
    #[serde(default = "default_interval_s")]
    interval_s: u64,
}

fn default_interval_s() -> u64 {
    60
}

fn start(api: &netweevil_api::InProcessApi, interval_s: u64) -> bool {
    api.start_live_data(Duration::from_secs(interval_s))
}

pub(crate) fn live_start(api: &netweevil_api::InProcessApi, body: &[u8]) -> Result<Value, OpError> {
    let request: LiveStart = parse(body, "live_start")?;
    Ok(json!({"started": start(api, request.interval_s)}))
}

/// The sources to get now, each with its request. A source whose request
/// cannot be made (no key) is polled at once, so that its status says why.
pub(crate) fn live_due(api: &netweevil_api::InProcessApi) -> Value {
    let relay = relay();
    let mut sources = Vec::new();
    for (feed_id, index) in api.due_live_sources() {
        let Some((source, known)) = api.live_source(&feed_id, index) else {
            api.release_live_source(&feed_id, index);
            continue;
        };
        let _ = relay.take_wanted();
        let label = source.label();
        let outcome = source.fetch(&known);
        match (outcome, relay.take_wanted()) {
            (Err(error), Some(request)) if is_not_relayed(&error) => {
                let mut request = describe(request, &[Some(label.as_str())]);
                request["public_url"] = json!(label);
                sources.push(json!({"feed_id": feed_id, "index": index, "request": request}));
            }
            _ => api.poll_live_source(&feed_id, index),
        }
    }
    json!({"started": api.live_data_on(), "sources": sources})
}

#[derive(Deserialize)]
struct Delivery {
    feed_id: String,
    index: usize,
    #[serde(default = "default_interval_s")]
    interval_s: u64,
    #[serde(flatten)]
    answer: Answer,
}

/// The answer of the page for one source. Starts live data in a worker that
/// does not have it yet.
pub(crate) fn live_deliver(
    api: &netweevil_api::InProcessApi,
    paths: &WorkspacePaths,
    body: &[u8],
) -> Result<Value, OpError> {
    let (head, bytes) = split_framed(body);
    let delivery: Delivery = parse(head, "live_deliver")?;
    start(api, delivery.interval_s);
    let outcome = answer_of(paths, &delivery.answer, bytes)?;
    let relay = relay();
    relay.answer_next(outcome);
    api.poll_live_source(&delivery.feed_id, delivery.index);
    // A source that made no request leaves the answer unused.
    relay.clear();
    Ok(json!({}))
}

#[derive(Deserialize)]
struct Release {
    feed_id: String,
    index: usize,
}

pub(crate) fn live_release(
    api: &netweevil_api::InProcessApi,
    body: &[u8],
) -> Result<Value, OpError> {
    let request: Release = parse(body, "live_release")?;
    api.release_live_source(&request.feed_id, request.index);
    Ok(json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_framed_body_splits_at_the_first_line_break() {
        assert_eq!(
            split_framed(b"{\"a\":1}\n\x00\n\x01"),
            (&b"{\"a\":1}"[..], &b"\x00\n\x01"[..])
        );
        assert_eq!(split_framed(b"{}"), (&b"{}"[..], &b""[..]));
    }

    #[test]
    fn only_the_headers_the_engine_reads_are_kept() {
        let paths =
            WorkspacePaths::discover(std::env::temp_dir().join("nw-wasm-feeds-test")).unwrap();
        let answer: Answer = serde_json::from_str(
            r#"{"status": 200, "headers": [["ETag", "\"a\""], ["Content-Length", "9"], ["Set-Cookie", "x"]]}"#,
        )
        .unwrap();
        let Ok(Ok(answer)) = answer_of(&paths, &answer, b"data") else {
            panic!("no answer");
        };
        assert_eq!(answer.headers, [("ETag".to_string(), "\"a\"".to_string())]);
        let refused: Answer = serde_json::from_str(r#"{"upload": "../x"}"#).unwrap();
        assert!(answer_of(&paths, &refused, b"").is_err());
    }
}
