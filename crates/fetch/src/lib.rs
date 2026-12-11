//! Downloads over HTTP.
//!
//! [`HttpTransport`] is one request and its response. The native
//! implementation is [`NativeTransport`]; the browser build has no sockets
//! and supplies its own. Everything above it is the same for both: redirects
//! that keep keys on their own host ([`send`]), retries ([`RetryPolicy`]),
//! and files that resume and replace atomically ([`fetch_file`]).

mod file;
#[cfg(not(target_family = "wasm"))]
mod native;
mod progress;
mod retry;
mod secrets;
mod transport;

pub use file::{
    FetchOutcome, FetchStatus, RemoteFile, ResumePlan, copy_body, file_name_from_url,
    parse_content_range, parse_md5_sidecar, probe_remote, resume_plan, source_identity,
    with_suffix,
};
pub use file::{fetch_file, fetch_text};
#[cfg(not(target_family = "wasm"))]
pub use native::{NativeTransport, Timeouts};
pub use progress::{Progress, format_bytes, format_progress};
pub use retry::{RetryPolicy, retry_after, retryable_status};
pub use secrets::Secrets;
pub use transport::{
    HttpHeader, HttpMethod, HttpRequest, HttpResponse, HttpTransport, MAX_REDIRECTS, send,
};

/// How NetWeevil names itself to the servers of feed publishers: the version
/// and the page of the project, and nothing about the user.
pub const USER_AGENT: &str = concat!(
    "netweevil/",
    env!("CARGO_PKG_VERSION"),
    " (+",
    env!("CARGO_PKG_REPOSITORY"),
    ")"
);

#[cfg(test)]
mod tests;
