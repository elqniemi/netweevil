//! GTFS Realtime over HTTP, for hosts with sockets.

use std::io::Read;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use ureq::http::HeaderMap;

use super::{Conditional, RealtimeSource, RealtimeSourceConfig, SourceResponse};

const USER_AGENT: &str = concat!(
    "netweevil/",
    env!("CARGO_PKG_VERSION"),
    " (+",
    env!("CARGO_PKG_REPOSITORY"),
    ")"
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpSourceLimits {
    /// For the whole request, from the connection to the last byte.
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
    config: RealtimeSourceConfig,
    limits: HttpSourceLimits,
    agent: ureq::Agent,
}

impl HttpSource {
    pub fn new(config: RealtimeSourceConfig, limits: HttpSourceLimits) -> Result<Self> {
        config.validate()?;
        // Keys in headers must not go to the host of a redirect.
        let redirects = if config.headers.is_empty() { 5 } else { 0 };
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(limits.timeout))
            .max_redirects(redirects)
            .max_redirects_will_error(redirects > 0)
            .http_status_as_error(false)
            .user_agent(USER_AGENT)
            .build()
            .new_agent();
        Ok(Self {
            config,
            limits,
            agent,
        })
    }
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name)?.to_str().ok().map(str::to_owned)
}

impl RealtimeSource for HttpSource {
    fn fetch(&self, known: &Conditional) -> Result<SourceResponse> {
        let mut request = self.agent.get(&self.config.url).header(
            "Accept",
            "application/x-protobuf, application/octet-stream, */*",
        );
        for (name, value) in &self.config.headers {
            request = request.header(name, value);
        }
        if let Some(etag) = &known.etag {
            request = request.header("If-None-Match", etag);
        }
        if let Some(last_modified) = &known.last_modified {
            request = request.header("If-Modified-Since", last_modified);
        }
        // The text of an error can hold the URL with its key.
        let mut response = request.call().map_err(|error| {
            let text = error.to_string();
            anyhow::anyhow!("{}", text.replace(&self.config.url, &self.label()))
        })?;
        let status = response.status().as_u16();
        match status {
            200 => {}
            304 => return Ok(SourceResponse::NotModified),
            300..=399 => bail!(
                "the server answers with a redirect (HTTP {status}); a source with headers needs the final URL"
            ),
            401 | 403 => bail!("the server refuses access (HTTP {status}); check the key"),
            _ => bail!("the server answers with HTTP {status}"),
        }
        let conditional = Conditional {
            etag: header(response.headers(), "etag"),
            last_modified: header(response.headers(), "last-modified"),
        };
        let mut bytes = Vec::new();
        response
            .body_mut()
            .with_config()
            .limit(u64::MAX)
            .reader()
            .take(self.limits.max_bytes + 1)
            .read_to_end(&mut bytes)
            .context("reading the answer")?;
        ensure!(
            bytes.len() as u64 <= self.limits.max_bytes,
            "the answer is larger than the limit of {} bytes",
            self.limits.max_bytes
        );
        Ok(SourceResponse::Data { bytes, conditional })
    }

    fn label(&self) -> String {
        self.config.label()
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use super::*;

    /// Answers one request after another with `answers` and gives back the
    /// requests.
    fn serve(answers: Vec<String>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/tu.pb?key=secret", listener.local_addr().unwrap());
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
            format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\n{closed}\r\n"),
            format!("HTTP/1.1 503 Busy\r\n{closed}\r\n"),
        ]);
        let mut config = RealtimeSourceConfig::new(url);
        config.headers.insert("X-Key".into(), "abc".into());
        let limits = HttpSourceLimits {
            timeout: Duration::from_secs(5),
            max_bytes: 8,
        };
        let source = HttpSource::new(config, limits).unwrap();
        let first = source.fetch(&Conditional::default()).unwrap();
        let SourceResponse::Data { bytes, conditional } = first else {
            panic!("no data");
        };
        assert_eq!(bytes, b"data");
        let second = source.fetch(&conditional).unwrap();
        assert!(matches!(second, SourceResponse::NotModified));
        for part in ["larger than the limit", "redirect", "HTTP 503"] {
            let error = format!("{:#}", source.fetch(&conditional).unwrap_err());
            assert!(error.contains(part) && !error.contains("secret"), "{error}");
        }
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
}
