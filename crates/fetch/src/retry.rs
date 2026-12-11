//! When to ask a server again, and how long to wait before that.

use std::time::{Duration, SystemTime};

use anyhow::{Result, bail};

use crate::secrets::Secrets;
use crate::transport::{HttpRequest, HttpResponse, HttpTransport, send};

#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    /// Requests in all, the first one included.
    pub attempts: u32,
    /// The wait before the second request. It doubles after that.
    pub first_wait: Duration,
    /// The longest wait. A server that asks for a longer one is not asked
    /// again.
    pub max_wait: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            attempts: 4,
            first_wait: Duration::from_secs(2),
            max_wait: Duration::from_secs(90),
        }
    }
}

/// Answers that can be different a moment later.
pub fn retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
}

/// The wait that a `Retry-After` header asks for, in seconds or as a date.
pub fn retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let date = httpdate::parse_http_date(value).ok()?;
    Some(date.duration_since(now).unwrap_or_default())
}

impl RetryPolicy {
    /// The wait before request number `attempt + 1`.
    pub fn wait(&self, attempt: u32) -> Duration {
        let factor = 1_u32 << attempt.saturating_sub(1).min(16);
        self.first_wait.saturating_mul(factor).min(self.max_wait)
    }

    /// Sends a request and repeats it after a failed connection or an answer
    /// such as 429 or 503. The last answer is returned as it is.
    pub fn send(
        &self,
        transport: &dyn HttpTransport,
        request: &HttpRequest,
        secrets: &Secrets,
    ) -> Result<HttpResponse> {
        let mut attempt = 1;
        loop {
            let outcome = send(transport, request, secrets);
            let last = attempt >= self.attempts.max(1);
            let wait = match &outcome {
                Ok(response) if retryable_status(response.status) && !last => {
                    let asked = response
                        .header("retry-after")
                        .and_then(|value| retry_after(value, SystemTime::now()));
                    if let Some(asked) = asked
                        && asked > self.max_wait
                    {
                        bail!(
                            "{} returned HTTP {} and asks to wait {} seconds; try again later",
                            secrets.redact(&response.url),
                            response.status,
                            asked.as_secs()
                        );
                    }
                    asked.unwrap_or_default().max(self.wait(attempt))
                }
                Err(_) if !last => self.wait(attempt),
                _ => return outcome,
            };
            std::thread::sleep(wait);
            attempt += 1;
        }
    }
}
