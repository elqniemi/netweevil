//! A transport for a host that makes the requests itself.
//!
//! The browser app runs the engine in a WebAssembly module that cannot wait
//! for the page's `fetch`. The page makes the request first and hands the
//! answer to [`Relay`]; the engine then runs the same code as on a computer,
//! and the exchange takes the answer that is there. A request without an
//! answer fails with [`NotRelayed`] and is kept, so that the host can ask
//! for it with [`Relay::take_wanted`], fetch it, and run the work again.

use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use anyhow::{Context, Result, anyhow};
use netweevil_fetch::{HttpMethod, HttpRequest, HttpResponse, HttpTransport};
use serde::Serialize;

/// The body of an answer: bytes, or a file that the host made readable.
#[derive(Debug, Clone)]
pub enum RelayBody {
    Bytes(Arc<[u8]>),
    File(PathBuf),
}

/// An answer that the host got for a request.
#[derive(Debug, Clone)]
pub struct RelayAnswer {
    pub status: u16,
    /// Only the headers that the engine reads: `etag`, `last-modified`,
    /// `retry-after`, `content-range`, and `location` of a redirect that the
    /// host did not follow. No `content-length`: a browser
    /// decompresses on its own, and the length would not fit the body.
    pub headers: Vec<(String, String)>,
    pub body: RelayBody,
}

/// A request that the host is asked to make. It holds the user's keys, so
/// it goes to the page that keeps them and nowhere else.
#[derive(Debug, Clone, Serialize)]
pub struct WantedRequest {
    pub url: String,
    pub head: bool,
    pub headers: Vec<WantedHeader>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WantedHeader {
    pub name: String,
    pub value: String,
    /// The header may not follow a redirect to another host. A host that
    /// cannot stop at a redirect asks for `redirect: "error"`.
    pub same_host_only: bool,
}

/// The host has not made the request yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotRelayed;

impl fmt::Display for NotRelayed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the page has not fetched this address yet")
    }
}

impl std::error::Error for NotRelayed {}

type Outcome = std::result::Result<RelayAnswer, String>;

#[derive(Default)]
struct State {
    /// By URL, with the key.
    answers: HashMap<String, Outcome>,
    /// For the next request, whatever its address.
    next: Option<Outcome>,
    /// The first request without an answer since the last
    /// [`Relay::take_wanted`].
    wanted: Option<WantedRequest>,
}

#[derive(Default)]
pub struct Relay {
    state: Mutex<State>,
}

impl Relay {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// The answer for `url`. An error is a request that failed in the host;
    /// its text must not hold the address or a key.
    pub fn answer(&self, url: &str, outcome: Outcome) {
        self.state().answers.insert(url.to_owned(), outcome);
    }

    /// The answer for the next request, whatever its address. For a live
    /// data source, whose address the host already had from this engine.
    pub fn answer_next(&self, outcome: Outcome) {
        self.state().next = Some(outcome);
    }

    /// Forgets the answers, so that the next request goes to the host again.
    pub fn clear(&self) {
        let mut state = self.state();
        state.answers.clear();
        state.next = None;
        state.wanted = None;
    }

    /// The first request that had no answer, once.
    pub fn take_wanted(&self) -> Option<WantedRequest> {
        self.state().wanted.take()
    }
}

impl HttpTransport for Relay {
    fn exchange(&self, request: &HttpRequest) -> Result<HttpResponse> {
        let outcome = {
            let mut state = self.state();
            match state.next.take() {
                Some(outcome) => outcome,
                None => match state.answers.get(&request.url) {
                    Some(outcome) => outcome.clone(),
                    None => {
                        if state.wanted.is_none() {
                            state.wanted = Some(WantedRequest {
                                url: request.url.clone(),
                                head: request.method == HttpMethod::Head,
                                headers: request
                                    .headers
                                    .iter()
                                    .map(|header| WantedHeader {
                                        name: header.name.clone(),
                                        value: header.value.clone(),
                                        same_host_only: header.same_host_only,
                                    })
                                    .collect(),
                            });
                        }
                        return Err(NotRelayed.into());
                    }
                },
            }
        };
        let answer = outcome.map_err(|error| anyhow!(error))?;
        let body: Box<dyn std::io::Read + Send> = match &answer.body {
            RelayBody::Bytes(bytes) => Box::new(Cursor::new(Arc::clone(bytes))),
            RelayBody::File(path) => {
                Box::new(File::open(path).with_context(|| format!("opening {}", path.display()))?)
            }
        };
        Ok(HttpResponse {
            status: answer.status,
            url: request.url.clone(),
            headers: answer.headers,
            body,
        })
    }
}

/// The relay of this process. The browser build gives it to every
/// [`crate::FeedStore::online`].
pub fn relay() -> &'static Arc<Relay> {
    static RELAY: OnceLock<Arc<Relay>> = OnceLock::new();
    RELAY.get_or_init(Arc::default)
}

/// Whether an error, or one of its causes, is [`NotRelayed`].
pub fn is_not_relayed(error: &anyhow::Error) -> bool {
    // Some callers pass the error on as text under a context of their own,
    // such as `requesting <address>`, so each cause is read as text too.
    let text = NotRelayed.to_string();
    error
        .chain()
        .any(|cause| cause.is::<NotRelayed>() || cause.to_string().contains(&text))
}
