//! One HTTP request, and the redirects after it.

use std::fmt;
use std::io::Read;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use url::{Host, Url};

use crate::secrets::Secrets;

pub const MAX_REDIRECTS: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Head,
}

#[derive(Clone)]
pub struct HttpHeader {
    pub name: String,
    pub value: String,
    /// Send the header only to the host of the request, and not to the host
    /// of a redirect. Keys have this, and so do all headers that a catalogue
    /// gives for one server.
    pub same_host_only: bool,
}

impl fmt::Debug for HttpHeader {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.same_host_only {
            write!(formatter, "{}: ***", self.name)
        } else {
            write!(formatter, "{}: {}", self.name, self.value)
        }
    }
}

/// A request without a body. `Debug` does not show the URL, because a URL
/// can hold a key.
#[derive(Clone)]
pub struct HttpRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: Vec<HttpHeader>,
    /// Follow a redirect from a public host to a local address too. For
    /// addresses that the user typed, and never for a catalogue address.
    pub local_redirects: bool,
    /// For one exchange, from the connection to the last byte of the body.
    /// `None` leaves the limits to the transport.
    pub timeout: Option<Duration>,
}

impl HttpRequest {
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: HttpMethod::Get,
            url: url.into(),
            headers: Vec::new(),
            local_redirects: false,
            timeout: None,
        }
    }

    pub fn head(url: impl Into<String>) -> Self {
        Self {
            method: HttpMethod::Head,
            ..Self::get(url)
        }
    }

    /// Adds a header that may follow a redirect to another host.
    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push(HttpHeader {
            name: name.to_string(),
            value: value.into(),
            same_host_only: false,
        });
        self
    }

    /// Adds a header for this host only.
    pub fn host_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push(HttpHeader {
            name: name.to_string(),
            value: value.into(),
            same_host_only: true,
        });
        self
    }
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

pub struct HttpResponse {
    pub status: u16,
    /// The URL that answered, after redirects.
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Box<dyn Read + Send>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    }

    pub fn content_length(&self) -> Option<u64> {
        self.header("content-length")?.parse().ok()
    }

    /// The body as text; an error when it is longer than `limit` bytes.
    pub fn text(self, limit: u64) -> Result<String> {
        let mut bytes = Vec::new();
        self.body.take(limit + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= limit,
            "the answer is longer than {limit} bytes"
        );
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// Sends one request and returns the answer as it is.
///
/// An implementation must not follow redirects: [`send`] does that, and
/// removes the keys when a redirect leaves the host. An implementation that
/// cannot stop at a redirect, such as one on the browser's `fetch`, must ask
/// for `redirect: "error"` when a header has `same_host_only`. A status that
/// is not 2xx is an answer and not an error.
///
/// The body must be the one that the server sent: a transport does not ask for
/// a compressed answer on its own. [`HttpRequest::timeout`] ends an exchange
/// that takes longer.
///
/// An error text must not contain the URL or a header value.
pub trait HttpTransport: Send + Sync {
    fn exchange(&self, request: &HttpRequest) -> Result<HttpResponse>;
}

/// Sends a request and follows redirects.
///
/// A redirect to another host, to another port or from `https` to `http`
/// does not get the headers that are for the first host only. A redirect that
/// carries a secret to another host is an error, and so is one from a public
/// host to an address of the local machine or network.
pub fn send(
    transport: &dyn HttpTransport,
    request: &HttpRequest,
    secrets: &Secrets,
) -> Result<HttpResponse> {
    let mut current = request.clone();
    let mut url = parse_http_url(&current.url)?;
    for _ in 0..=MAX_REDIRECTS {
        let response = transport
            .exchange(&current)
            .map_err(|error| anyhow::anyhow!("{}", secrets.redact(&format!("{error:#}"))))
            .with_context(|| format!("requesting {}", secrets.redact(url.as_str())))?;
        if !matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            return Ok(HttpResponse {
                url: url.to_string(),
                ..response
            });
        }
        let Some(location) = response.header("location") else {
            return Ok(response);
        };
        let next = url.join(location).with_context(|| {
            format!(
                "{} redirects to an address that is not a URL",
                secrets.redact(url.as_str())
            )
        })?;
        ensure!(
            matches!(next.scheme(), "http" | "https"),
            "{} redirects to a {} address",
            secrets.redact(url.as_str()),
            next.scheme()
        );
        if !keeps_keys(&url, &next) {
            ensure!(
                !secrets.is_in(next.as_str()),
                "{} redirects to another host with the key in the address; the request was stopped",
                secrets.redact(url.as_str())
            );
            current.headers.retain(|header| !header.same_host_only);
        }
        ensure!(
            current.local_redirects || is_local(&url) || !is_local(&next),
            "{} redirects to a local address; the request was stopped",
            secrets.redact(url.as_str())
        );
        current.url = next.to_string();
        url = next;
    }
    bail!(
        "{} redirects more than {MAX_REDIRECTS} times",
        secrets.redact(&request.url)
    )
}

fn parse_http_url(raw: &str) -> Result<Url> {
    // The parse error is given without the text: it can hold a key.
    let url = Url::parse(raw).map_err(|error| anyhow::anyhow!("not a URL: {error}"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https"),
        "only http and https addresses can be downloaded, not {}",
        url.scheme()
    );
    Ok(url)
}

/// Whether the second address is the same server, over a connection that is
/// not weaker.
fn keeps_keys(from: &Url, to: &Url) -> bool {
    if from.host() != to.host() {
        return false;
    }
    match (from.scheme(), to.scheme()) {
        ("http", "https") => from.port().is_none() && to.port().is_none(),
        (from_scheme, to_scheme) => {
            from_scheme == to_scheme && from.port_or_known_default() == to.port_or_known_default()
        }
    }
}

fn is_local(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name == "localhost" || name.ends_with(".localhost"),
        Some(Host::Ipv4(ip)) => is_local_v4(ip),
        Some(Host::Ipv6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.to_ipv4_mapped().is_some_and(is_local_v4)
        }
        None => true,
    }
}

fn is_local_v4(ip: std::net::Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified()
}
