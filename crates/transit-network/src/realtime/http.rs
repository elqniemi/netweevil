//! GTFS Realtime over HTTP. The requests go through the transport of the host,
//! so redirects, keys and limits follow the rules of `netweevil-fetch`.

use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use netweevil_fetch::{HttpRequest, HttpTransport, Secrets, retry_after};

use super::{Conditional, RealtimeSource, RealtimeSourceConfig, SourceResponse, TryLater};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpSourceLimits {
    /// For one exchange, from the connection to the last byte.
    pub timeout: Duration,
    /// Size of the answer after decompression.
    pub max_bytes: u64,
}

impl Default for HttpSourceLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(20),
            max_bytes: 128 * 1024 * 1024,
        }
    }
}

/// A source at an HTTP address.
pub struct HttpSource {
    request: HttpRequest,
    secrets: Secrets,
    label: String,
    max_bytes: u64,
    transport: Arc<dyn HttpTransport>,
}

impl HttpSource {
    /// A source that the user added. Its headers, and the login and the query
    /// of its address, can hold keys: they stay on its host and out of every
    /// message.
    pub fn new(
        config: &RealtimeSourceConfig,
        limits: HttpSourceLimits,
        transport: Arc<dyn HttpTransport>,
    ) -> Result<Self> {
        config.validate()?;
        let mut request = HttpRequest::get(&config.url);
        request.local_redirects = true;
        let mut secrets = Secrets::new();
        for (name, value) in &config.headers {
            request = request.host_header(name, value);
            secrets.add(value);
        }
        for part in url_secrets(&config.url) {
            secrets.add(part);
        }
        Ok(Self::of_request(
            request,
            secrets,
            config.label(),
            limits,
            transport,
        ))
    }

    /// A source with a request that the host made. `label` names it in
    /// messages and has no key.
    pub fn of_request(
        mut request: HttpRequest,
        secrets: Secrets,
        label: String,
        limits: HttpSourceLimits,
        transport: Arc<dyn HttpTransport>,
    ) -> Self {
        request.timeout = Some(limits.timeout);
        Self {
            request: request
                .header(
                    "Accept",
                    "application/x-protobuf, application/octet-stream, */*",
                )
                .header("Accept-Encoding", "gzip"),
            secrets,
            label,
            max_bytes: limits.max_bytes,
            transport,
        }
    }
}

/// The parts of an address that can be a key.
fn url_secrets(url: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let url = url.split('#').next().unwrap_or_default();
    let (address, query) = url.split_once('?').unwrap_or((url, ""));
    if let Some((login, _)) = address
        .split_once("://")
        .and_then(|(_, rest)| rest.split('/').next())
        .and_then(|host| host.rsplit_once('@'))
    {
        parts.push(login);
        parts.extend(login.split_once(':').map(|(_, password)| password));
    }
    parts.push(query);
    // Short values, such as `v=2`, are in many other texts.
    let values = query.split('&').filter_map(|part| part.split_once('='));
    parts.extend(values.map(|(_, value)| value).filter(|v| v.len() >= 8));
    parts.retain(|part| !part.is_empty());
    parts
}

impl RealtimeSource for HttpSource {
    fn fetch(&self, known: &Conditional) -> Result<SourceResponse> {
        let mut request = self.request.clone();
        if let Some(etag) = &known.etag {
            request = request.header("If-None-Match", etag);
        }
        if let Some(last_modified) = &known.last_modified {
            request = request.header("If-Modified-Since", last_modified);
        }
        // No second try: the poller asks again, with a longer wait each time.
        let response = netweevil_fetch::send(&*self.transport, &request, &self.secrets)?;
        match response.status {
            200 => {}
            304 => return Ok(SourceResponse::NotModified),
            401 | 403 => bail!(
                "the server refuses access (HTTP {}); check the key",
                response.status
            ),
            status => {
                let asked = response.header("retry-after");
                match asked.and_then(|value| retry_after(value, SystemTime::now())) {
                    Some(wait) => return Err(TryLater { status, wait }.into()),
                    None => bail!("the server answers with HTTP {status}"),
                }
            }
        }
        let header = |name: &str| response.header(name).map(str::to_owned);
        let conditional = Conditional {
            etag: header("etag"),
            last_modified: header("last-modified"),
        };
        let mut bytes = self.read(response.body)?;
        // Some transports, as that of a browser, decompress on their own. A
        // message never starts like a gzip file.
        if bytes.starts_with(&[0x1f, 0x8b]) {
            bytes = self.read(flate2::read::MultiGzDecoder::new(bytes.as_slice()))?;
        }
        Ok(SourceResponse::Data { bytes, conditional })
    }

    fn label(&self) -> String {
        self.label.clone()
    }
}

impl HttpSource {
    fn read(&self, body: impl Read) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        body.take(self.max_bytes + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| anyhow::anyhow!("{}", self.secrets.redact(&error.to_string())))
            .context("reading the answer")?;
        ensure!(
            bytes.len() as u64 <= self.max_bytes,
            "the answer is larger than the limit of {} bytes",
            self.max_bytes
        );
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use netweevil_fetch::{NativeTransport, Timeouts, USER_AGENT};

    use super::*;

    /// Answers one request after another with `answers` and gives back the
    /// requests.
    fn serve(answers: Vec<String>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/tu.pb?key=secret-value",
            listener.local_addr().unwrap()
        );
        let server = std::thread::spawn(move || {
            answers
                .into_iter()
                .map(|answer| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut request = String::new();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    while !request.ends_with("\r\n\r\n") {
                        reader.read_line(&mut request).unwrap();
                    }
                    stream.write_all(answer.as_bytes()).unwrap();
                    request.to_lowercase()
                })
                .collect()
        });
        (url, server)
    }

    fn ok(headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn requests_are_conditional_and_answers_have_limits() {
        let closed = "Connection: close\r\nContent-Length: 0\r\n";
        let (url, server) = serve(vec![
            ok("ETag: \"v1\"\r\n", "data"),
            format!("HTTP/1.1 304 Not Modified\r\n{closed}\r\n"),
            ok("", "much more data"),
            format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/?key=secret-value\r\n{closed}\r\n"
            ),
            format!("HTTP/1.1 503 Busy\r\n{closed}\r\n"),
            format!("HTTP/1.1 429 Slow down\r\nRetry-After: 900\r\n{closed}\r\n"),
        ]);
        let mut config = RealtimeSourceConfig::new(url);
        config.headers.insert("X-Key".into(), "abc".into());
        let transport = Arc::new(NativeTransport::new(USER_AGENT, Timeouts::default()));
        let limits = HttpSourceLimits {
            timeout: Duration::from_secs(5),
            max_bytes: 8,
        };
        let source = HttpSource::new(&config, limits, transport).unwrap();
        let first = source.fetch(&Conditional::default()).unwrap();
        let SourceResponse::Data { bytes, conditional } = first else {
            panic!("no data");
        };
        assert_eq!(bytes, b"data");
        let second = source.fetch(&conditional).unwrap();
        assert!(matches!(second, SourceResponse::NotModified));
        for part in [
            "larger than the limit",
            "another host with the key",
            "HTTP 503",
        ] {
            let error = format!("{:#}", source.fetch(&conditional).unwrap_err());
            assert!(error.contains(part) && !error.contains("secret"), "{error}");
        }
        let error = source.fetch(&conditional).unwrap_err();
        let wait = Duration::from_secs(900);
        assert_eq!(error.downcast_ref(), Some(&TryLater { status: 429, wait }));
        let requests = server.join().unwrap();
        assert!(
            requests[0].contains("x-key: abc") && requests[0].contains("user-agent: netweevil/")
        );
        assert!(!requests[0].contains("if-none-match"));
        assert!(requests[1].contains("if-none-match: \"v1\""));
        // Nothing listens there any more.
        let error = format!("{:#}", source.fetch(&conditional).unwrap_err());
        assert!(!error.contains("secret"), "{error}");
    }

    #[test]
    fn a_compressed_answer_is_read_up_to_the_limit() {
        struct Gzip(Vec<u8>);
        impl HttpTransport for Gzip {
            fn exchange(&self, request: &HttpRequest) -> Result<netweevil_fetch::HttpResponse> {
                assert_eq!(request.timeout, Some(HttpSourceLimits::default().timeout));
                Ok(netweevil_fetch::HttpResponse {
                    status: 200,
                    url: request.url.clone(),
                    headers: Vec::new(),
                    body: Box::new(std::io::Cursor::new(self.0.clone())),
                })
            }
        }
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        encoder.write_all(&[7; 5_000]).unwrap();
        let transport = Arc::new(Gzip(encoder.finish().unwrap()));
        let read = |max_bytes| {
            let limits = HttpSourceLimits {
                max_bytes,
                ..Default::default()
            };
            let config = RealtimeSourceConfig::new("https://example.test/tu.pb");
            let source = HttpSource::new(&config, limits, transport.clone()).unwrap();
            source.fetch(&Conditional::default())
        };
        let SourceResponse::Data { bytes, .. } = read(5_000).unwrap() else {
            panic!("no data");
        };
        assert_eq!(bytes, [7; 5_000]);
        assert!(read(4_999).is_err());
    }
}
