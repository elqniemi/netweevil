//! Times of live data for people.

use anyhow::{Context, Result};

/// A moment as RFC 3339 in UTC.
pub(crate) fn utc(unix_s: i64) -> Result<String> {
    Ok(chrono::DateTime::from_timestamp(unix_s, 0)
        .context("a time of the live data is out of range")?
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}
