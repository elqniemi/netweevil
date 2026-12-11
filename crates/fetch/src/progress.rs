//! Progress lines of a download.

use std::time::{Duration, Instant};

const PROGRESS_INTERVAL: Duration = Duration::from_secs(2);

/// A progress line on stderr, at most one every two seconds.
pub struct Progress {
    enabled: bool,
    start_bytes: u64,
    total: Option<u64>,
    started: Instant,
    last: Instant,
}

impl Progress {
    pub fn new(start_bytes: u64, total: Option<u64>, enabled: bool) -> Self {
        let now = Instant::now();
        Self {
            enabled,
            start_bytes,
            total,
            started: now,
            last: now,
        }
    }

    pub fn update(&mut self, bytes: u64) {
        if self.enabled && self.last.elapsed() >= PROGRESS_INTERVAL {
            self.last = Instant::now();
            eprint!("\r{}", self.line(bytes));
        }
    }

    pub fn finish(&self, bytes: u64) {
        if self.enabled {
            eprintln!("\r{}", self.line(bytes));
        }
    }

    fn line(&self, bytes: u64) -> String {
        let seconds = self.started.elapsed().as_secs_f64();
        let rate = (bytes - self.start_bytes) as f64 / seconds.max(1e-3);
        format_progress(bytes, self.total, rate)
    }
}

pub fn format_progress(bytes: u64, total: Option<u64>, rate_bytes_per_s: f64) -> String {
    match total {
        Some(total) if total > 0 => format!(
            "{} of {} ({:.1}%) at {}/s   ",
            format_bytes(bytes as f64),
            format_bytes(total as f64),
            bytes as f64 * 100.0 / total as f64,
            format_bytes(rate_bytes_per_s)
        ),
        _ => format!(
            "{} at {}/s   ",
            format_bytes(bytes as f64),
            format_bytes(rate_bytes_per_s)
        ),
    }
}

pub fn format_bytes(bytes: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}
