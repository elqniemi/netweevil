use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

use super::*;

#[test]
fn md5_sidecar_and_content_range_parse() {
    assert_eq!(
        parse_md5_sidecar("D41D8CD98F00B204E9800998ECF8427E  netherlands-latest.osm.pbf\n"),
        Some("d41d8cd98f00b204e9800998ecf8427e".into())
    );
    assert_eq!(parse_md5_sidecar("not-a-digest"), None);
    assert_eq!(parse_md5_sidecar(""), None);
    assert_eq!(
        parse_content_range("bytes 100-199/200"),
        Some((100, 199, Some(200)))
    );
    assert_eq!(parse_content_range("bytes 5-9/*"), Some((5, 9, None)));
    assert_eq!(parse_content_range("items 1-2/3"), None);
}

#[test]
fn resume_plan_follows_part_state() {
    let source = "http://h/f 100";
    assert_eq!(
        resume_plan(0, Some(source), source, Some(100)),
        ResumePlan::Restart
    );
    assert_eq!(
        resume_plan(40, Some(source), source, Some(100)),
        ResumePlan::Resume(40)
    );
    assert_eq!(
        resume_plan(100, Some(source), source, Some(100)),
        ResumePlan::Complete
    );
    assert_eq!(
        resume_plan(140, Some(source), source, Some(100)),
        ResumePlan::Restart
    );
    assert_eq!(
        resume_plan(40, Some("http://h/other 100"), source, Some(100)),
        ResumePlan::Restart
    );
    assert_eq!(
        resume_plan(40, None, source, Some(100)),
        ResumePlan::Restart
    );
    assert_eq!(
        resume_plan(40, Some("http://h/f"), "http://h/f", None),
        ResumePlan::Resume(40)
    );
}

#[test]
fn progress_lines_show_bytes_percent_and_rate() {
    assert_eq!(
        format_progress(512 << 20, Some(1 << 30), 2.5 * 1024.0 * 1024.0),
        "512.0 MiB of 1.0 GiB (50.0%) at 2.5 MiB/s   "
    );
    assert_eq!(format_progress(100, None, 10.0), "100 B at 10 B/s   ");
}

/// A minimal HTTP/1.1 server for one file, its `.md5` sidecar and an optional
/// redirect, recording each request line and Range header.
struct Stub {
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
}

#[derive(Clone)]
struct StubConfig {
    body: Vec<u8>,
    md5: Option<String>,
    ranges: bool,
}

impl Stub {
    fn start(config: StubConfig) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&requests);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let config = config.clone();
                let log = Arc::clone(&log);
                thread::spawn(move || serve(stream, &config, &log));
            }
        });
        Self { base, requests }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

fn serve(stream: TcpStream, config: &StubConfig, log: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut stream = stream;
    loop {
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
            return;
        }
        let mut range = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("range")
            {
                range = Some(value.trim().to_string());
            }
        }
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_string();
        let path = parts.next().unwrap_or_default().to_string();
        log.lock().unwrap().push(match &range {
            Some(range) => format!("{method} {path} {range}"),
            None => format!("{method} {path}"),
        });

        let (status, headers, body): (&str, Vec<String>, Vec<u8>) = match path.as_str() {
            "/latest.osm.pbf" => (
                "307 Temporary Redirect",
                vec!["Location: /dated.osm.pbf".into()],
                Vec::new(),
            ),
            "/dated.osm.pbf.md5" => match &config.md5 {
                Some(md5) => (
                    "200 OK",
                    Vec::new(),
                    format!("{md5}  dated.osm.pbf\n").into_bytes(),
                ),
                None => ("404 Not Found", Vec::new(), Vec::new()),
            },
            "/dated.osm.pbf" => {
                let total = config.body.len();
                let start = range
                    .as_deref()
                    .filter(|_| config.ranges)
                    .and_then(|range| range.strip_prefix("bytes="))
                    .and_then(|range| range.strip_suffix('-'))
                    .and_then(|start| start.parse::<usize>().ok());
                match start {
                    Some(start) if start < total => (
                        "206 Partial Content",
                        vec![
                            format!("Content-Range: bytes {start}-{}/{total}", total - 1),
                            "Accept-Ranges: bytes".into(),
                        ],
                        config.body[start..].to_vec(),
                    ),
                    Some(_) => ("416 Range Not Satisfiable", Vec::new(), Vec::new()),
                    None => ("200 OK", Vec::new(), config.body.clone()),
                }
            }
            _ => ("404 Not Found", Vec::new(), Vec::new()),
        };
        let mut head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n", body.len());
        for header in headers {
            head.push_str(&header);
            head.push_str("\r\n");
        }
        head.push_str("\r\n");
        if stream.write_all(head.as_bytes()).is_err() {
            return;
        }
        if method != "HEAD" && stream.write_all(&body).is_err() {
            return;
        }
        let _ = stream.flush();
    }
}

fn test_body() -> Vec<u8> {
    (0..300_000_u32).map(|i| (i * 31 % 251) as u8).collect()
}

fn body_md5(body: &[u8]) -> String {
    format!("{:x}", md5::compute(body))
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "netweevil-fetch-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn test_agent() -> NativeTransport {
    NativeTransport::new(USER_AGENT, Timeouts::default())
}

#[test]
fn downloads_follow_redirects_verify_md5_and_skip_current_files() {
    let body = test_body();
    let stub = Stub::start(StubConfig {
        md5: Some(body_md5(&body)),
        body: body.clone(),
        ranges: true,
    });
    let dir = temp_dir("fresh");
    let agent = test_agent();
    let url = stub.url("/latest.osm.pbf");

    let outcome = fetch_file(&agent, &url, &dir, false, false).expect("download");
    assert_eq!(outcome.status, FetchStatus::Downloaded);
    assert_eq!(outcome.path, dir.join("latest.osm.pbf"));
    assert_eq!(fs::read(&outcome.path).unwrap(), body);
    assert!(!dir.join("latest.osm.pbf.part").exists());
    assert!(!dir.join("latest.osm.pbf.part.source").exists());

    let outcome = fetch_file(&agent, &url, &dir, false, false).expect("current");
    assert_eq!(outcome.status, FetchStatus::Current);
    let gets = stub
        .requests()
        .iter()
        .filter(|line| line.starts_with("GET /dated.osm.pbf") && !line.contains(".md5"))
        .count();
    assert_eq!(gets, 1, "{:?}", stub.requests());

    let outcome = fetch_file(&agent, &url, &dir, true, false).expect("forced");
    assert_eq!(outcome.status, FetchStatus::Downloaded);
    assert_eq!(fs::read(&outcome.path).unwrap(), body);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn partial_downloads_resume_with_a_range_request() {
    let body = test_body();
    let stub = Stub::start(StubConfig {
        md5: Some(body_md5(&body)),
        body: body.clone(),
        ranges: true,
    });
    let dir = temp_dir("resume");
    let source = source_identity(&stub.url("/dated.osm.pbf"), Some(body.len() as u64));
    fs::write(dir.join("latest.osm.pbf.part"), &body[..123_456]).unwrap();
    fs::write(dir.join("latest.osm.pbf.part.source"), &source).unwrap();

    let outcome = fetch_file(
        &test_agent(),
        &stub.url("/latest.osm.pbf"),
        &dir,
        false,
        false,
    )
    .expect("resume");
    assert_eq!(outcome.status, FetchStatus::Downloaded);
    assert_eq!(fs::read(&outcome.path).unwrap(), body);
    assert!(
        stub.requests()
            .contains(&"GET /dated.osm.pbf bytes=123456-".to_string()),
        "{:?}",
        stub.requests()
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn resume_restarts_when_the_server_ignores_ranges_or_the_source_changed() {
    let body = test_body();
    let stub = Stub::start(StubConfig {
        md5: Some(body_md5(&body)),
        body: body.clone(),
        ranges: false,
    });
    let dir = temp_dir("norange");
    let source = source_identity(&stub.url("/dated.osm.pbf"), Some(body.len() as u64));
    fs::write(dir.join("latest.osm.pbf.part"), &body[..1000]).unwrap();
    fs::write(dir.join("latest.osm.pbf.part.source"), &source).unwrap();
    let outcome = fetch_file(
        &test_agent(),
        &stub.url("/latest.osm.pbf"),
        &dir,
        false,
        false,
    )
    .expect("full");
    assert_eq!(fs::read(&outcome.path).unwrap(), body);

    fs::remove_file(&outcome.path).unwrap();
    fs::write(dir.join("latest.osm.pbf.part"), b"stale bytes").unwrap();
    fs::write(
        dir.join("latest.osm.pbf.part.source"),
        "http://elsewhere/x 5",
    )
    .unwrap();
    let outcome = fetch_file(
        &test_agent(),
        &stub.url("/latest.osm.pbf"),
        &dir,
        false,
        false,
    )
    .expect("fresh");
    assert_eq!(fs::read(&outcome.path).unwrap(), body);
    let requests = stub.requests();
    assert_eq!(
        requests.last().map(String::as_str),
        Some("GET /dated.osm.pbf"),
        "{requests:?}"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn md5_mismatch_fails_without_renaming() {
    let body = test_body();
    let stub = Stub::start(StubConfig {
        md5: Some("0123456789abcdef0123456789abcdef".into()),
        body,
        ranges: true,
    });
    let dir = temp_dir("mismatch");
    let error = fetch_file(
        &test_agent(),
        &stub.url("/latest.osm.pbf"),
        &dir,
        false,
        false,
    )
    .expect_err("md5 mismatch")
    .to_string();
    assert!(error.contains("md5 mismatch"), "{error}");
    assert!(!dir.join("latest.osm.pbf").exists());
    assert!(!dir.join("latest.osm.pbf.part").exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn downloads_without_an_md5_sidecar_check_the_length() {
    let body = test_body();
    let stub = Stub::start(StubConfig {
        md5: None,
        body: body.clone(),
        ranges: true,
    });
    let dir = temp_dir("nomd5");
    let agent = test_agent();
    let url = stub.url("/dated.osm.pbf");
    let outcome = fetch_file(&agent, &url, &dir, false, false).expect("download");
    assert_eq!(outcome.path, dir.join("dated.osm.pbf"));
    assert_eq!(fs::read(&outcome.path).unwrap(), body);
    let outcome = fetch_file(&agent, &url, &dir, false, false).expect("current");
    assert_eq!(outcome.status, FetchStatus::Current);
    assert!(fetch_file(&agent, &stub.url("/missing.osm.pbf"), &dir, false, false).is_err());
    fs::remove_dir_all(&dir).unwrap();
}

/// Answers from a list, and what was asked.
struct Script {
    answers: Mutex<Vec<(u16, Vec<(&'static str, &'static str)>)>>,
    asked: Mutex<Vec<HttpRequest>>,
}

impl Script {
    fn new(mut answers: Vec<(u16, Vec<(&'static str, &'static str)>)>) -> Self {
        answers.reverse();
        Self {
            answers: Mutex::new(answers),
            asked: Mutex::new(Vec::new()),
        }
    }

    /// The URL and the header names of each request.
    fn asked(&self) -> Vec<(String, Vec<String>)> {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .map(|request| {
                let names = request.headers.iter().map(|header| header.name.clone());
                (request.url.clone(), names.collect())
            })
            .collect()
    }
}

impl HttpTransport for Script {
    fn exchange(&self, request: &HttpRequest) -> anyhow::Result<HttpResponse> {
        self.asked.lock().unwrap().push(request.clone());
        let answer = self.answers.lock().unwrap().pop();
        let Some((status, headers)) = answer else {
            anyhow::bail!("no connection to {}", request.url);
        };
        Ok(HttpResponse {
            status,
            url: request.url.clone(),
            headers: headers
                .into_iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: Box::new(std::io::empty()),
        })
    }
}

#[test]
fn a_redirect_to_another_host_does_not_get_the_key() {
    let script = Script::new(vec![
        (302, vec![("Location", "/b")]),
        (302, vec![("Location", "https://cdn.example/c")]),
        (200, vec![]),
    ]);
    let request = HttpRequest::get("https://feed.example/a")
        .header("Accept", "*/*")
        .host_header("x-key", "s3cret");
    let mut secrets = Secrets::new();
    secrets.add("s3cret");
    let response = send(&script, &request, &secrets).unwrap();
    assert_eq!(response.url, "https://cdn.example/c");
    let names = script.asked();
    assert_eq!(names[1].1, ["Accept", "x-key"]);
    assert_eq!(names[2].1, ["Accept"]);

    // The same host without TLS is another server too.
    let script = Script::new(vec![
        (301, vec![("Location", "http://feed.example/a")]),
        (200, vec![]),
    ]);
    send(&script, &request, &secrets).unwrap();
    assert_eq!(script.asked()[1].1, ["Accept"]);

    // A server that copies the key into the next address is stopped.
    let script = Script::new(vec![(
        302,
        vec![("Location", "https://other.example/?k=s3cret")],
    )]);
    let error = send(&script, &request, &secrets).err().unwrap();
    assert!(!format!("{error:#}").contains("s3cret"), "{error:#}");
    assert_eq!(script.asked().len(), 1);

    let script = Script::new(vec![(302, vec![("Location", "http://127.0.0.1/admin")])]);
    let error = send(&script, &request, &secrets).err().unwrap();
    assert!(error.to_string().contains("local address"), "{error:#}");
}

#[test]
fn retries_stop_at_the_limit_and_follow_retry_after() {
    use std::time::Duration;
    let policy = RetryPolicy {
        attempts: 3,
        first_wait: Duration::from_millis(1),
        max_wait: Duration::from_secs(5),
    };
    let request = HttpRequest::get("https://feed.example/a?key=s3cret");
    let mut secrets = Secrets::new();
    secrets.add("s3cret");

    let script = Script::new(vec![
        (429, vec![("Retry-After", "0")]),
        (503, vec![]),
        (200, vec![]),
    ]);
    assert_eq!(
        policy.send(&script, &request, &secrets).unwrap().status,
        200
    );
    let script = Script::new(vec![(404, vec![]), (200, vec![])]);
    assert_eq!(
        policy.send(&script, &request, &secrets).unwrap().status,
        404
    );

    let script = Script::new(vec![(429, vec![("Retry-After", "3600")]), (200, vec![])]);
    let error = policy.send(&script, &request, &secrets).err().unwrap();
    assert!(error.to_string().contains("3600 seconds"), "{error:#}");
    assert!(!error.to_string().contains("s3cret"), "{error:#}");

    // Three failed connections; the URL of the error has no key.
    let script = Script::new(vec![]);
    let error = policy.send(&script, &request, &secrets).err().unwrap();
    assert_eq!(script.asked().len(), 3);
    assert!(!format!("{error:#}").contains("s3cret"), "{error:#}");

    let now = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let date = httpdate::fmt_http_date(now + Duration::from_secs(30));
    assert_eq!(retry_after(&date, now), Some(Duration::from_secs(30)));
}
