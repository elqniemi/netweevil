//! The catalogue of a workspace: the one in the binary, or a newer one that
//! `transit catalog update` wrote.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use netweevil_feeds::{
    Catalog, CatalogRevision, SourceFiles, build_catalog, decode_catalog, embedded_catalog,
    encode_catalog, read_feed_files,
};
use netweevil_fetch::{HttpRequest, HttpResponse, Secrets};
use netweevil_persist::{read_json, write_json};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use crate::FeedStore;

/// Where the four sources are.
#[derive(Debug, Clone)]
pub struct SourceUrls {
    pub transitous: String,
    pub atlas: String,
    pub mobility_database: String,
    pub licenses: String,
}

impl Default for SourceUrls {
    fn default() -> Self {
        Self {
            transitous:
                "https://codeload.github.com/public-transport/transitous/tar.gz/refs/heads/main"
                    .to_string(),
            atlas:
                "https://codeload.github.com/transitland/transitland-atlas/tar.gz/refs/heads/main"
                    .to_string(),
            mobility_database: "https://files.mobilitydatabase.org/feeds_v2.csv".to_string(),
            licenses: format!("{}license.json", netweevil_feeds::MIRROR_BASE_URL),
        }
    }
}

/// A source larger than this is not read.
const MAX_SOURCE_BYTES: u64 = 128 << 20;

pub struct LoadedCatalog {
    pub catalog: Catalog,
    /// True for a catalogue that `transit catalog update` wrote.
    pub updated: bool,
    /// Why the updated catalogue was not used.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CatalogUpdate {
    /// False when the catalogue was current already.
    pub changed: bool,
    pub before: Option<CatalogRevision>,
    pub after: CatalogRevision,
    pub feeds: usize,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// Feeds whose entry changed.
    pub modified: usize,
    /// Entries of the sources that could not be read in full.
    pub diagnostics: usize,
}

/// Validators of the four downloads, by source name.
#[derive(Debug, Default, Serialize, Deserialize)]
struct SourceStates {
    #[serde(default)]
    sources: BTreeMap<String, SourceState>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SourceState {
    url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_modified: Option<String>,
}

struct Source {
    body: Vec<u8>,
    state: SourceState,
}

impl Source {
    /// The date of the file, or a short hash of it.
    fn revision(&self) -> String {
        self.state
            .last_modified
            .as_deref()
            .and_then(|value| httpdate::parse_http_date(value).ok())
            .map(|time| OffsetDateTime::from(time).date().to_string())
            .unwrap_or_else(|| hex::encode(Sha256::digest(&self.body))[..10].to_string())
    }

    fn text(self, name: &str) -> Result<String> {
        String::from_utf8(self.body).with_context(|| format!("{name} is not UTF-8"))
    }
}

impl FeedStore {
    /// The file that [`Self::update_catalog`] writes.
    pub fn catalog_path(&self) -> PathBuf {
        self.state_dir().join("catalog.json.gz")
    }

    fn source_states_path(&self) -> PathBuf {
        self.state_dir().join("sources.json")
    }

    /// The newer one of the updated and the built-in catalogue. A damaged
    /// file gives the built-in one and a note.
    pub fn catalog(&self) -> Result<LoadedCatalog> {
        let path = self.catalog_path();
        let mut note = None;
        let updated = match fs::read(&path) {
            Ok(bytes) => match decode_catalog(&bytes) {
                Ok(catalog) => Some(catalog),
                Err(error) => {
                    note = Some(format!(
                        "{} was not used: {error:#}; run `netweevil transit catalog update` to replace it",
                        path.display()
                    ));
                    None
                }
            },
            Err(_) => None,
        };
        let embedded = embedded_catalog().transpose()?;
        let (catalog, updated) = match (updated, embedded) {
            (Some(updated), Some(embedded)) if updated.revision.date < embedded.revision.date => {
                (embedded, false)
            }
            (Some(updated), _) => (updated, true),
            (None, Some(embedded)) => (embedded, false),
            (None, None) => {
                if let Some(note) = note {
                    bail!(note);
                }
                bail!(
                    "this build has no feed catalogue; expected a file at {}",
                    path.display()
                )
            }
        };
        Ok(LoadedCatalog {
            catalog,
            updated,
            note,
        })
    }

    /// Builds a new catalogue from the current sources. Any failure leaves
    /// the old one in use.
    pub fn update_catalog(&self) -> Result<CatalogUpdate> {
        let _lock = self.lock("catalog")?;
        let before = self.catalog().ok();
        let states: SourceStates = read_json(self.source_states_path()).unwrap_or_default();
        let current = before.as_ref().is_some_and(|loaded| loaded.updated);

        let names = ["transitous", "atlas", "mobility_database", "licenses"];
        let mut sources = Vec::new();
        for name in names {
            let known = states.sources.get(name).filter(|_| current);
            sources.push(self.source(name, known)?);
        }
        if let Some(loaded) = &before
            && sources.iter().all(Option::is_none)
        {
            return Ok(CatalogUpdate {
                before: Some(loaded.catalog.revision.clone()),
                after: loaded.catalog.revision.clone(),
                feeds: loaded.catalog.feeds.len(),
                ..CatalogUpdate::default()
            });
        }
        // One source changed, and the resolver needs all four.
        let mut complete = Vec::new();
        for (name, source) in names.into_iter().zip(sources) {
            complete.push(match source {
                Some(source) => source,
                None => self
                    .source(name, None)?
                    .with_context(|| format!("{name}: the server sent no file"))?,
            });
        }
        let [transitous, atlas, mobility, licenses] =
            <[Source; 4]>::try_from(complete).map_err(|_| anyhow::anyhow!("four sources"))?;
        let states = SourceStates {
            sources: names
                .into_iter()
                .zip([&transitous, &atlas, &mobility, &licenses])
                .map(|(name, source)| (name.to_string(), source.state.clone()))
                .collect(),
        };

        let feed_list = read_feed_files(transitous.body.as_slice(), ".json")
            .context("reading the Transitous feed list")?;
        let atlas = read_feed_files(atlas.body.as_slice(), ".dmfr.json")
            .context("reading the Transitland Atlas")?;
        let catalog = build_catalog(&SourceFiles {
            regions: feed_list.files,
            atlas: atlas.files,
            revision: CatalogRevision {
                transitous: feed_list
                    .commit
                    .context("the feed list archive has no commit id")?,
                transitland_atlas: atlas.commit.context("the Atlas archive has no commit id")?,
                mobility_database: mobility.revision(),
                licenses: licenses.revision(),
                date: feed_list
                    .date
                    .context("the feed list archive has no date")?,
            },
            mobility_database: mobility.text("the Mobility Database table")?,
            licenses: licenses.text("the licence list")?,
        })?;
        let usable = |catalog: &Catalog| {
            let usable = catalog.feeds.iter().filter(|feed| feed.is_usable());
            usable.count()
        };
        if let Some(loaded) = &before {
            let (old, new) = (usable(&loaded.catalog), usable(&catalog));
            ensure!(
                new * 2 >= old,
                "the new catalogue has {new} usable timetables and the old one {old}; the old one stays"
            );
        }

        let mut update = CatalogUpdate {
            changed: true,
            after: catalog.revision.clone(),
            feeds: catalog.feeds.len(),
            diagnostics: catalog.diagnostics.len(),
            ..CatalogUpdate::default()
        };
        if let Some(loaded) = &before {
            update.before = Some(loaded.catalog.revision.clone());
            let mut old = loaded
                .catalog
                .feeds
                .iter()
                .map(|feed| (feed.id.as_str(), feed))
                .collect::<HashMap<_, _>>();
            for feed in &catalog.feeds {
                match old.remove(feed.id.as_str()) {
                    None => update.added.push(feed.id.clone()),
                    Some(known) if known != feed => update.modified += 1,
                    Some(_) => {}
                }
            }
            update.removed = old.into_keys().map(str::to_string).collect();
            update.removed.sort();
        }

        let path = self.catalog_path();
        let partial = path.with_extension("gz.partial");
        fs::write(&partial, encode_catalog(&catalog)?)
            .with_context(|| format!("writing {}", partial.display()))?;
        fs::rename(&partial, &path).with_context(|| format!("replacing {}", path.display()))?;
        write_json(self.source_states_path(), &states)?;
        Ok(update)
    }

    /// One source; `None` when the server says that it did not change.
    fn source(&self, name: &str, known: Option<&SourceState>) -> Result<Option<Source>> {
        let url = match name {
            "transitous" => &self.sources.transitous,
            "atlas" => &self.sources.atlas,
            "mobility_database" => &self.sources.mobility_database,
            _ => &self.sources.licenses,
        };
        let mut request = HttpRequest::get(url);
        if let Some(known) = known.filter(|known| known.url == *url) {
            request = conditional(
                request,
                known.etag.as_deref(),
                known.last_modified.as_deref(),
            );
        }
        let response = self
            .retries
            .send(self.transport()?, &request, &Secrets::new())?;
        match response.status {
            304 => return Ok(None),
            200 => {}
            status => bail!("{url} returned HTTP {status}; the catalogue was not changed"),
        }
        let state = SourceState {
            url: url.clone(),
            etag: header(&response, "etag"),
            last_modified: header(&response, "last-modified"),
        };
        let mut body = Vec::new();
        std::io::copy(
            &mut std::io::Read::take(response.body, MAX_SOURCE_BYTES + 1),
            &mut body,
        )
        .with_context(|| format!("downloading {url}"))?;
        ensure!(
            body.len() as u64 <= MAX_SOURCE_BYTES,
            "{url} is larger than {MAX_SOURCE_BYTES} bytes"
        );
        Ok(Some(Source { body, state }))
    }
}

pub(crate) fn header(response: &HttpResponse, name: &str) -> Option<String> {
    response
        .header(name)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

pub(crate) fn conditional(
    mut request: HttpRequest,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> HttpRequest {
    if let Some(etag) = etag {
        request = request.header("If-None-Match", etag);
    }
    if let Some(date) = last_modified {
        request = request.header("If-Modified-Since", date);
    }
    request
}
