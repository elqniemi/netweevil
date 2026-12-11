//! Downloads a feed of the catalogue to a file, and remembers where the file
//! came from.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail, ensure};
use netweevil_feeds::{
    CatalogFeed, CatalogRevision, Credentials, Endpoint, MissingKey, ReadyRequest, local_feed_id,
};
use netweevil_fetch::{
    HttpRequest, Progress, Secrets, copy_body, parse_content_range, with_suffix,
};
use netweevil_persist::manifest::now_rfc3339;
use netweevil_persist::{read_json, write_json};
use netweevil_transit::TransitFeedDownloadSource;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::catalog::{conditional, header};
use crate::{FeedStore, check};

/// What a user of the mirror must know.
pub const MIRROR_TERMS: &str = "The mirror is a service of the Transitous project. Its files are filtered for that project, and its operators do not allow commercial use of their service: check their terms first.";

/// The error of a store without a transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoDownload;

impl fmt::Display for NoDownload {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("downloads are off (offline)")
    }
}

/// The state of one downloaded feed, in
/// `.netweevil/transit_catalog/downloads/<id>.json`. It has no key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub catalog_id: String,
    pub catalog_revision: String,
    pub url: String,
    pub source: TransitFeedDownloadSource,
    pub path: String,
    pub downloaded_at: String,
    /// The last time that the server was asked.
    pub checked_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    pub sha256: String,
    pub size_bytes: u64,
}

impl DownloadRecord {
    /// The file is there and has the recorded length.
    pub fn has_file(&self) -> bool {
        fs::metadata(&self.path).is_ok_and(|meta| meta.len() == self.size_bytes)
    }
}

#[derive(Debug, Clone)]
pub struct FetchOptions {
    pub out_dir: PathBuf,
    /// Use the copy of the Transitous project when the publisher does not
    /// give the file.
    pub mirror: bool,
    /// Download again, also when the file is current.
    pub force: bool,
    /// Progress lines on stderr.
    pub progress: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FetchState {
    Downloaded,
    /// The server has the same file as before.
    Unchanged,
    /// The catalogue asks for a pause between two requests, and it is not
    /// over.
    NotDue,
}

#[derive(Debug, Clone)]
pub struct FetchedFeed {
    pub record: DownloadRecord,
    pub state: FetchState,
    pub notes: Vec<String>,
}

/// Validators of a partial file, next to it.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct PartState {
    url: String,
    etag: Option<String>,
    last_modified: Option<String>,
}

impl PartState {
    /// A weak tag does not name the bytes, so it cannot continue a file.
    fn validator(&self) -> Option<&str> {
        self.etag
            .as_deref()
            .filter(|tag| !tag.starts_with("W/"))
            .or(self.last_modified.as_deref())
    }
}

/// One address with its keys.
struct Address {
    ready: ReadyRequest,
    secrets: Secrets,
    source: TransitFeedDownloadSource,
    inner_file: Option<String>,
    min_interval_days: Option<u32>,
}

impl Address {
    fn request(&self, head: bool) -> HttpRequest {
        host_request(&self.ready, head)
    }
}

/// The request for an address of the catalogue. Its headers stay on its host.
pub(crate) fn host_request(ready: &ReadyRequest, head: bool) -> HttpRequest {
    let mut request = if head {
        HttpRequest::head(&ready.url)
    } else {
        HttpRequest::get(&ready.url)
    };
    for (name, value) in &ready.headers {
        request = request.host_header(name, value);
    }
    request
}

/// An endpoint of a feed, the timetable or live data, with the user's key. A
/// missing key names the feed and the page to get one.
pub(crate) fn ready_request(
    credentials: &Credentials,
    feed: &CatalogFeed,
    endpoint: &Endpoint,
) -> Result<(ReadyRequest, Secrets)> {
    let ready = credentials
        .request_for(&feed.id, endpoint)
        .map_err(|error| match error.downcast::<MissingKey>() {
            Ok(mut missing) => {
                if missing.info_url.is_none() {
                    let of_feed = feed.endpoint.auth.as_ref();
                    missing.info_url = of_feed
                        .and_then(|auth| auth.info_url.clone())
                        .or_else(|| feed.license.url.clone())
                        .or_else(|| feed.license.publisher.as_ref()?.url.clone());
                }
                missing.into()
            }
            Err(error) => error,
        })?;
    let mut secrets = Secrets::new();
    for value in &ready.secrets {
        secrets.add(value);
    }
    Ok((ready, secrets))
}

impl FeedStore {
    fn record_path(&self, catalog_id: &str) -> PathBuf {
        self.state_dir()
            .join("downloads")
            .join(format!("{}.json", local_feed_id(catalog_id)))
    }

    /// What is known about the last download of a feed.
    pub fn download_record(&self, catalog_id: &str) -> Option<DownloadRecord> {
        read_json(self.record_path(catalog_id)).ok()
    }

    /// The ids of all feeds that were downloaded.
    pub fn downloaded_feeds(&self) -> Result<Vec<DownloadRecord>> {
        let directory = self.state_dir().join("downloads");
        if !directory.is_dir() {
            return Ok(Vec::new());
        }
        let mut records = netweevil_persist::list_json_files(&directory)?
            .into_iter()
            .filter_map(|path| read_json::<DownloadRecord>(path).ok())
            .collect::<Vec<_>>();
        records.sort_by(|a, b| a.catalog_id.cmp(&b.catalog_id));
        Ok(records)
    }

    fn publisher(&self, feed: &CatalogFeed) -> Result<Address> {
        if let Some(reason) = feed.why_not_usable() {
            bail!("{}: {reason}", feed.id);
        }
        let (ready, secrets) = ready_request(&self.credentials()?, feed, &feed.endpoint)?;
        Ok(Address {
            ready,
            secrets,
            source: TransitFeedDownloadSource::Publisher,
            inner_file: feed.endpoint.inner_file.clone(),
            min_interval_days: feed.endpoint.min_interval_days,
        })
    }

    fn mirror(&self, file: &str) -> Address {
        let url = netweevil_feeds::mirror_url(&self.mirror_base, file);
        Address {
            ready: ReadyRequest {
                url: url.clone(),
                public_url: url,
                ..ReadyRequest::default()
            },
            secrets: Secrets::new(),
            source: TransitFeedDownloadSource::TransitousMirror,
            inner_file: None,
            min_interval_days: None,
        }
    }

    /// Downloads a feed, or finds that the local file is current. The address
    /// of the publisher comes first; the mirror only with
    /// [`FetchOptions::mirror`], and only when the publisher fails.
    pub fn fetch_feed(
        &self,
        feed: &CatalogFeed,
        revision: &CatalogRevision,
        options: &FetchOptions,
    ) -> Result<FetchedFeed> {
        let _lock = self.lock(&feed.local_id())?;
        let mirror = feed.mirror_file.as_deref().filter(|_| feed.is_mirrored());
        let error = match self
            .publisher(feed)
            .and_then(|address| self.fetch_address(feed, revision, &address, options))
        {
            Ok(fetched) => return Ok(fetched),
            Err(error) if error.is::<NoDownload>() => return Err(error),
            Err(error) => error,
        };
        match mirror {
            Some(file) if options.mirror => {
                let _turn = self.mirror_turn.lock();
                let mut fetched = self
                    .fetch_address(feed, revision, &self.mirror(file), options)
                    .with_context(|| format!("{error:#}; the mirror failed too"))?;
                fetched
                    .notes
                    .insert(0, format!("from the Transitous mirror, because: {error:#}"));
                Ok(fetched)
            }
            _ => Err(error),
        }
    }

    fn fetch_address(
        &self,
        feed: &CatalogFeed,
        revision: &CatalogRevision,
        address: &Address,
        options: &FetchOptions,
    ) -> Result<FetchedFeed> {
        self.transport()?;
        self.fetch_file(feed, revision, address, options)
            .map_err(|error| {
                // Nothing below here may show a key, whatever wrote the text.
                anyhow!("{}", address.secrets.redact(&format!("{error:#}")))
            })
    }

    fn fetch_file(
        &self,
        feed: &CatalogFeed,
        revision: &CatalogRevision,
        address: &Address,
        options: &FetchOptions,
    ) -> Result<FetchedFeed> {
        let out_dir = &options.out_dir;
        fs::create_dir_all(out_dir).with_context(|| format!("creating {}", out_dir.display()))?;
        let path = out_dir.join(format!("{}.gtfs.zip", feed.local_id()));
        let known = self
            .download_record(&feed.id)
            .filter(|record| record.url == address.ready.public_url && record.has_file());

        if let (Some(record), Some(days), false) =
            (&known, address.min_interval_days, options.force)
            && let Ok(checked) = OffsetDateTime::parse(&record.checked_at, &Rfc3339)
            && OffsetDateTime::now_utc() < checked + time::Duration::days(i64::from(days))
        {
            return Ok(FetchedFeed {
                record: self.at_path(record, &path)?,
                state: FetchState::NotDue,
                notes: vec![format!(
                    "the server was asked less than {days} days ago; the catalogue asks for that pause"
                )],
            });
        }

        let part = with_suffix(&path, ".part");
        let validators = known.as_ref().filter(|_| !options.force);
        let Some(state) = self.download(address, &part, validators, options)? else {
            let record = known.context("the server sent no file")?;
            let record = DownloadRecord {
                checked_at: now_rfc3339()?,
                ..self.at_path(&record, &path)?
            };
            write_json(self.record_path(&feed.id), &record)?;
            return Ok(FetchedFeed {
                record,
                state: FetchState::Unchanged,
                notes: Vec::new(),
            });
        };

        let work = with_suffix(&path, ".work");
        let prepared = check::prepare(&part, &work, address.inner_file.as_deref(), &self.limits);
        let note = match prepared {
            Ok(note) => note,
            Err(error) => {
                for file in [&part, &work, &part_state_path(&part)] {
                    let _ = fs::remove_file(file);
                }
                return Err(error.context(address.ready.public_url.clone()));
            }
        };
        let (sha256, size_bytes) = file_sha256(&part)?;
        fs::rename(&part, &path)
            .with_context(|| format!("renaming {} to {}", part.display(), path.display()))?;
        let _ = fs::remove_file(part_state_path(&part));
        let now = now_rfc3339()?;
        let same = known.as_ref().filter(|known| known.sha256 == sha256);
        let record = DownloadRecord {
            catalog_id: feed.id.clone(),
            catalog_revision: revision.to_string(),
            url: address.ready.public_url.clone(),
            source: address.source,
            path: path.display().to_string(),
            downloaded_at: now.clone(),
            checked_at: now,
            etag: state.etag,
            last_modified: state.last_modified,
            sha256,
            size_bytes,
        };
        write_json(self.record_path(&feed.id), &record)?;
        Ok(FetchedFeed {
            state: match same {
                Some(_) => FetchState::Unchanged,
                None => FetchState::Downloaded,
            },
            record,
            notes: note.into_iter().collect(),
        })
    }

    /// A current file can lie in another directory; it is copied and not
    /// downloaded again.
    fn at_path(&self, record: &DownloadRecord, path: &Path) -> Result<DownloadRecord> {
        let source = Path::new(&record.path);
        if source == path {
            return Ok(record.clone());
        }
        let same = fs::canonicalize(source).ok() == fs::canonicalize(path).ok();
        if !same || !path.exists() {
            let work = with_suffix(path, ".work");
            fs::copy(source, &work)
                .with_context(|| format!("copying {} to {}", source.display(), path.display()))?;
            fs::rename(&work, path)?;
        }
        let record = DownloadRecord {
            path: path.display().to_string(),
            ..record.clone()
        };
        write_json(self.record_path(&record.catalog_id), &record)?;
        Ok(record)
    }

    /// Writes the body to `part` and continues a broken transfer. `None` is
    /// the answer 304.
    fn download(
        &self,
        address: &Address,
        part: &Path,
        known: Option<&DownloadRecord>,
        options: &FetchOptions,
    ) -> Result<Option<PartState>> {
        let transport = self.transport()?;
        let url = &address.ready.public_url;
        let state_path = part_state_path(part);
        if options.force {
            let _ = fs::remove_file(part);
        }
        let mut attempt = 1;
        loop {
            let old = read_json::<PartState>(&state_path)
                .ok()
                .filter(|state| state.url == *url);
            let have = fs::metadata(part).map_or(0, |meta| meta.len());
            let resume = old
                .as_ref()
                .and_then(PartState::validator)
                .filter(|_| have > 0);
            let mut request = address.request(false);
            if let Some(validator) = resume {
                request = request
                    .header("Range", format!("bytes={have}-"))
                    .header("If-Range", validator);
            } else if let Some(known) = known {
                request = conditional(
                    request,
                    known.etag.as_deref(),
                    known.last_modified.as_deref(),
                );
            }
            let response = self.retries.send(transport, &request, &address.secrets)?;
            let state = PartState {
                url: url.clone(),
                etag: header(&response, "etag"),
                last_modified: header(&response, "last-modified"),
            };
            let (start, mut file) = match response.status {
                304 if known.is_some() && resume.is_none() => return Ok(None),
                206 => {
                    let (start, _, _) = response
                        .header("content-range")
                        .and_then(parse_content_range)
                        .with_context(|| format!("{url} sent a part without Content-Range"))?;
                    ensure!(
                        resume.is_some() && start == have,
                        "{url} sent bytes from {start}, not from {have}"
                    );
                    (have, OpenOptions::new().append(true).open(part)?)
                }
                200 => {
                    // Another file than the one that the part is from, or a
                    // server without ranges.
                    write_json(&state_path, &state)?;
                    let file = File::create(part)
                        .with_context(|| format!("creating {}", part.display()))?;
                    (0, file)
                }
                416 if resume.is_some() && attempt < self.retries.attempts => {
                    fs::remove_file(part)?;
                    attempt += 1;
                    continue;
                }
                status => bail!(status_error(url, status, !address.ready.secrets.is_empty())),
            };
            let total = response.content_length().map(|length| start + length);
            let mut progress = Progress::new(start, total, options.progress);
            let mut body = response.body;
            let copied = copy_body(
                &mut body,
                &mut file,
                start,
                Some(self.limits.download_bytes),
                &mut |_, written| progress.update(written),
            )
            .and_then(|written| {
                if let Some(total) = total
                    && written != total
                {
                    bail!("the server sent {written} of {total} bytes");
                }
                Ok(written)
            });
            match copied {
                Ok(written) => {
                    file.sync_all()?;
                    progress.finish(written);
                    return Ok(Some(state));
                }
                Err(error) if attempt >= self.retries.attempts => {
                    return Err(error.context(format!(
                        "downloading {url}; run the command again to continue"
                    )));
                }
                Err(_) => {
                    let _ = file.sync_all();
                    std::thread::sleep(self.retries.wait(attempt));
                    attempt += 1;
                }
            }
        }
    }

    /// The length of each download that the server tells without sending
    /// it. One request for each feed, and no second try.
    pub fn download_sizes(&self, feeds: &[&CatalogFeed]) -> Vec<Option<u64>> {
        let sizes = Mutex::new(vec![None; feeds.len()]);
        self.for_each_host(feeds, &|index, feed| {
            let size = self.publisher(feed).ok().and_then(|address| {
                let request = address.request(true);
                let response =
                    netweevil_fetch::send(self.transport().ok()?, &request, &address.secrets)
                        .ok()?;
                (response.status == 200)
                    .then(|| response.content_length())
                    .flatten()
                    .filter(|size| *size > 0)
            });
            sizes.lock().expect("sizes")[index] = size;
        });
        sizes.into_inner().expect("sizes")
    }

    /// Downloads several feeds, at most four at a time and one at a time
    /// from each server. `done` gets each result when it is there.
    pub fn fetch_feeds(
        &self,
        feeds: &[&CatalogFeed],
        revision: &CatalogRevision,
        options: &FetchOptions,
        done: &(dyn Fn(usize, &Result<FetchedFeed>) + Sync),
    ) -> Vec<Result<FetchedFeed>> {
        let results = Mutex::new(feeds.iter().map(|_| None).collect::<Vec<_>>());
        self.for_each_host(feeds, &|index, feed| {
            let result = self.fetch_feed(feed, revision, options);
            done(index, &result);
            results.lock().expect("results")[index] = Some(result);
        });
        results
            .into_inner()
            .expect("results")
            .into_iter()
            .map(|result| result.unwrap_or_else(|| bail!("the download did not run")))
            .collect()
    }

    fn for_each_host(&self, feeds: &[&CatalogFeed], work: &(dyn Fn(usize, &CatalogFeed) + Sync)) {
        let mut hosts = BTreeMap::<&str, Vec<usize>>::new();
        for (index, feed) in feeds.iter().enumerate() {
            let url = feed.endpoint.url.as_deref().unwrap_or_default();
            let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
            let host = rest.split(['/', '?']).next().unwrap_or_default();
            hosts.entry(host).or_default().push(index);
        }
        let workers = hosts.len().min(4);
        let queue = Mutex::new(hosts.into_values());
        let run = || {
            loop {
                let next = queue.lock().expect("queue").next();
                let Some(group) = next else { break };
                for index in group {
                    work(index, feeds[index]);
                }
            }
        };
        if workers < 2 || cfg!(target_family = "wasm") {
            return run();
        }
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(run);
            }
        });
    }
}

/// A failed download for the user. It names the mirror when that could help.
pub fn describe_failure(feed: &CatalogFeed, error: &anyhow::Error, mirror: bool) -> String {
    let mut text = format!("{error:#}");
    if feed.is_mirrored() && !mirror && !error.is::<NoDownload>() {
        text.push_str(
            ". The Transitous mirror has a copy; NetWeevil uses it only when you allow that with the mirror option",
        );
    }
    text
}

fn status_error(url: &str, status: u16, has_key: bool) -> String {
    let hint = match status {
        401 | 403 if has_key => ": the server does not accept your key",
        401 | 403 => ": the server does not allow the download",
        404 | 410 => ": the file is not there any more",
        429 => ": the server got too many requests; try again later",
        _ => "",
    };
    format!("{url} returned HTTP {status}{hint}")
}

fn part_state_path(part: &Path) -> PathBuf {
    with_suffix(part, ".json")
}

fn file_sha256(path: &Path) -> Result<(String, u64)> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1 << 20];
    let mut length = 0;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok((hex::encode(hasher.finalize()), length));
        }
        hasher.update(&buffer[..read]);
        length += read as u64;
    }
}
