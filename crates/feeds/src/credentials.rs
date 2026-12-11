//! The user's own keys.
//!
//! A key comes from an environment variable or from a file that only its
//! owner can read. It is never part of a catalogue, and [`ReadyRequest`]
//! carries the list of secret values so that a caller can keep them out of
//! messages.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::model::{AuthPart, AuthPlace, Endpoint, local_feed_id};

/// Names a credentials file that replaces the one of the workspace.
pub const CREDENTIALS_FILE_ENV: &str = "NETWEEVIL_FEED_CREDENTIALS";
const KEY_ENV_PREFIX: &str = "NETWEEVIL_FEED_KEY_";

type Values = BTreeMap<String, String>;

/// Keys by feed and by host. `Debug` does not show them.
#[derive(Clone, Default)]
pub struct Credentials {
    feeds: BTreeMap<String, Values>,
    hosts: BTreeMap<String, Values>,
    environment: Values,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Credentials({} feeds, {} hosts, {} variables)",
            self.feeds.len(),
            self.hosts.len(),
            self.environment.len()
        )
    }
}

/// A request that can be sent: the address with the user's key, and the
/// headers.
#[derive(Clone, Default)]
pub struct ReadyRequest {
    pub url: String,
    /// All of these are for the host of `url` only.
    pub headers: Vec<(String, String)>,
    /// The address without the key, for messages and manifests.
    pub public_url: String,
    /// The user's values, in the forms in which they are sent.
    pub secrets: Vec<String>,
}

impl fmt::Debug for ReadyRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers = self.headers.iter().map(|(name, _)| name);
        formatter
            .debug_struct("ReadyRequest")
            .field("public_url", &self.public_url)
            .field("headers", &headers.collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// The feed needs a key that the user has not given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingKey {
    pub feed_id: String,
    /// Names of the missing parts.
    pub parts: Vec<String>,
    pub info_url: Option<String>,
}

impl fmt::Display for MissingKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "feed '{}' needs your own key ({})",
            self.feed_id,
            self.parts.join(", ")
        )?;
        if let Some(page) = &self.info_url {
            write!(formatter, "; get one at {page}")?;
        }
        write!(
            formatter,
            "; give it in the environment variable {} or in the credentials file",
            match self.parts.as_slice() {
                [_] => env_name(&self.feed_id, None),
                parts => parts
                    .iter()
                    .map(|part| env_name(&self.feed_id, Some(part)))
                    .collect::<Vec<_>>()
                    .join(", "),
            }
        )
    }
}

impl std::error::Error for MissingKey {}

/// `NETWEEVIL_FEED_KEY_FI_FINTRAFFIC`, and with a part
/// `NETWEEVIL_FEED_KEY_IT_VENEZIA__X_BUSONE_KEY`.
pub fn env_name(feed_id: &str, part: Option<&str>) -> String {
    let clean = |text: &str| {
        text.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect::<String>()
    };
    let mut name = format!("{KEY_ENV_PREFIX}{}", clean(&local_feed_id(feed_id)));
    if let Some(part) = part {
        name.push_str("__");
        name.push_str(&clean(part));
    }
    name
}

impl Credentials {
    /// Reads the environment and a credentials file. The file of
    /// `NETWEEVIL_FEED_CREDENTIALS` must exist; `default_file` can be absent.
    pub fn load(default_file: &Path) -> Result<Self> {
        let environment = std::env::vars()
            .filter(|(name, value)| name.starts_with(KEY_ENV_PREFIX) && !value.is_empty())
            .collect();
        let mut credentials = match std::env::var_os(CREDENTIALS_FILE_ENV) {
            Some(path) => Self::from_file(&PathBuf::from(path))?,
            None if default_file.exists() => Self::from_file(default_file)?,
            None => Self::default(),
        };
        credentials.environment = environment;
        Ok(credentials)
    }

    pub fn from_file(path: &Path) -> Result<Self> {
        check_owner_only(path)?;
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("reading {}", path.display()))
    }

    /// Tables by feed id (`["fi/fintraffic"]`) or by host
    /// (`["host:api.511.org"]`) with `key = "..."`, or with one value for
    /// each named part.
    pub fn parse(text: &str) -> Result<Self> {
        // The parser quotes the text in its error, and the text has keys.
        let document: toml::Table = text.parse().map_err(|error: toml::de::Error| {
            let line = error
                .span()
                .map_or(0, |span| text[..span.start.min(text.len())].lines().count());
            anyhow::anyhow!("the credentials file is not valid TOML near line {line}")
        })?;
        let mut credentials = Self::default();
        for (name, value) in document {
            let Some(table) = value.as_table() else {
                bail!("`{name}` is not a table; write [\"<region>/<feed>\"] and key = \"...\"");
            };
            let mut values = Values::new();
            for (field, value) in table {
                let Some(value) = value.as_str() else {
                    bail!("`{field}` of `{name}` is not a text");
                };
                values.insert(field.to_ascii_lowercase(), value.trim().to_string());
            }
            match name.strip_prefix("host:") {
                Some(host) => credentials.hosts.insert(host.to_ascii_lowercase(), values),
                None => credentials.feeds.insert(name, values),
            };
        }
        Ok(credentials)
    }

    /// Adds a key for one feed. For tests, and for a host that keeps the keys
    /// itself.
    pub fn set(&mut self, feed_id: &str, part: Option<&str>, value: &str) {
        self.feeds.entry(feed_id.to_string()).or_default().insert(
            part.unwrap_or("key").to_ascii_lowercase(),
            value.to_string(),
        );
    }

    /// Removes the keys of one feed. True when it had some.
    pub fn remove(&mut self, feed_id: &str) -> bool {
        self.feeds.remove(feed_id).is_some()
    }

    /// The feeds that have keys, with the names of the parts. The values
    /// are not given.
    pub fn feed_parts(&self) -> Vec<(String, Vec<String>)> {
        self.feeds
            .iter()
            .map(|(feed_id, values)| (feed_id.clone(), values.keys().cloned().collect()))
            .collect()
    }

    /// The keys of the feeds and hosts in the form that [`Self::parse`]
    /// reads. The keys of the environment are left out. For a host that
    /// keeps the file itself, such as the browser app.
    pub fn to_toml(&self) -> String {
        let mut document = toml::Table::new();
        let tables = self
            .feeds
            .iter()
            .map(|(name, values)| (name.clone(), values))
            .chain(
                self.hosts
                    .iter()
                    .map(|(host, values)| (format!("host:{host}"), values)),
            );
        for (name, values) in tables {
            let table = values
                .iter()
                .map(|(field, value)| (field.clone(), toml::Value::String(value.clone())))
                .collect();
            document.insert(name, toml::Value::Table(table));
        }
        document.to_string()
    }

    fn find(
        &self,
        feed_id: &str,
        host: Option<&str>,
        part: &AuthPart,
        only: bool,
    ) -> Option<String> {
        let name = part.name.to_ascii_lowercase();
        let of = |values: &Values| {
            if part.place == AuthPlace::Basic
                && let (Some(user), Some(password)) = (values.get("user"), values.get("password"))
            {
                return Some(format!("{user}:{password}"));
            }
            values
                .get(&name)
                .or_else(|| only.then(|| values.get("key")).flatten())
                .cloned()
        };
        self.environment
            .get(&env_name(feed_id, Some(&part.name)))
            .or_else(|| {
                only.then(|| self.environment.get(&env_name(feed_id, None)))
                    .flatten()
            })
            .cloned()
            .or_else(|| self.feeds.get(feed_id).and_then(of))
            .or_else(|| self.hosts.get(&host?.to_ascii_lowercase()).and_then(of))
            .filter(|value| !value.is_empty())
    }

    /// The request for an endpoint of a feed: a timetable, or a
    /// [`crate::RealtimeSource`].
    pub fn request_for(&self, feed_id: &str, endpoint: &Endpoint) -> Result<ReadyRequest> {
        let host = endpoint.url.as_deref().and_then(host_of);
        let mut ready = ReadyRequest {
            url: endpoint.url.clone().unwrap_or_default(),
            public_url: endpoint.url.clone().unwrap_or_default(),
            ..ReadyRequest::default()
        };
        // A user with an own key can replace one that the list publishes.
        for header in &endpoint.headers {
            let part = AuthPart {
                place: AuthPlace::Header,
                name: header.name.clone(),
            };
            let value = match self.find(feed_id, host, &part, false) {
                Some(value) => {
                    check_header_value(feed_id, &header.name, &value)?;
                    ready.secrets.push(value.clone());
                    value
                }
                None => header.value.clone(),
            };
            ready.headers.push((header.name.clone(), value));
        }
        if let Some(auth) = &endpoint.auth {
            let only = auth.parts.len() == 1;
            let mut missing = Vec::new();
            for part in &auth.parts {
                match self.find(feed_id, host, part, only) {
                    Some(value) => apply(&mut ready, feed_id, part, &value)?,
                    None => missing.push(part.name.clone()),
                }
            }
            if !missing.is_empty() {
                return Err(MissingKey {
                    feed_id: feed_id.to_string(),
                    parts: missing,
                    info_url: auth.info_url.clone(),
                }
                .into());
            }
        }
        ensure!(
            !ready.url.is_empty(),
            "feed '{feed_id}' has no download address"
        );
        Ok(ready)
    }
}

fn apply(ready: &mut ReadyRequest, feed_id: &str, part: &AuthPart, value: &str) -> Result<()> {
    ready.secrets.push(value.to_string());
    match part.place {
        AuthPlace::Header => {
            check_header_value(feed_id, &part.name, value)?;
            ready.headers.push((part.name.clone(), value.to_string()));
        }
        AuthPlace::Basic => {
            ensure!(
                value.contains(':'),
                "the login of feed '{feed_id}' is not `user:password`"
            );
            let encoded = base64(value.as_bytes());
            ready.secrets.push(encoded.clone());
            if let Some((_, password)) = value.split_once(':') {
                ready.secrets.push(password.to_string());
            }
            ready
                .headers
                .push(("Authorization".to_string(), format!("Basic {encoded}")));
        }
        AuthPlace::Query => {
            let encoded = percent_encode(value);
            ready.url = with_parameter(&ready.url, &part.name, &encoded);
            ready.secrets.push(encoded);
        }
        AuthPlace::Url => {
            ensure!(
                value.starts_with("https://") || value.starts_with("http://"),
                "the address of feed '{feed_id}' in the credentials is not an http(s) URL"
            );
            ready.url = value.to_string();
            ready.public_url = match host_of(value) {
                Some(host) => format!("personal address at {host}"),
                None => "personal address".to_string(),
            };
            // The host is in messages; what comes after it is secret.
            let after_host = value
                .split_once("://")
                .and_then(|(_, rest)| rest.find(['/', '?']).map(|at| &rest[at..]));
            if let Some(path) = after_host.filter(|path| path.len() > 1) {
                ready.secrets.push(path.to_string());
                if let Some((_, query)) = path.split_once('?') {
                    ready.secrets.push(query.to_string());
                }
            }
        }
    }
    Ok(())
}

fn check_header_value(feed_id: &str, name: &str, value: &str) -> Result<()> {
    ensure!(
        value.chars().all(|c| !c.is_control()),
        "the value for `{name}` of feed '{feed_id}' has a line break or another control character"
    );
    Ok(())
}

/// The URL with a query parameter set, in front of a fragment.
fn with_parameter(url: &str, name: &str, encoded: &str) -> String {
    let url = url.split('#').next().unwrap_or(url);
    let name = percent_encode(name);
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let mut pairs = query
        .split('&')
        .filter(|pair| !pair.is_empty() && pair.split('=').next() != Some(name.as_str()))
        .map(str::to_string)
        .collect::<Vec<_>>();
    pairs.push(format!("{name}={encoded}"));
    format!("{path}?{}", pairs.join("&"))
}

fn percent_encode(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn host_of(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    let host = host.split(':').next()?;
    (!host.is_empty()).then_some(host)
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let word = chunk
            .iter()
            .chain([0_u8, 0].iter())
            .take(3)
            .fold(0_u32, |word, byte| word << 8 | u32::from(*byte));
        for position in 0..4 {
            if position <= chunk.len() {
                let index = word >> (18 - 6 * position) & 63;
                text.push(char::from(ALPHABET[index as usize]));
            } else {
                text.push('=');
            }
        }
    }
    text
}

#[cfg(unix)]
fn check_owner_only(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)
        .with_context(|| format!("reading {}", path.display()))?
        .permissions()
        .mode();
    ensure!(
        mode & 0o077 == 0,
        "other users can read the credentials file {0}; run `chmod 600 {0}`",
        path.display()
    );
    Ok(())
}

/// Windows and WASI have no such mode bits.
#[cfg(not(unix))]
fn check_owner_only(_path: &Path) -> Result<()> {
    Ok(())
}
