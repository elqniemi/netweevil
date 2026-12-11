//! Values that must not reach a log, a file or an answer.

use std::fmt;

/// The secret values of one request. They are the user's keys, in the form
/// in which they are sent.
#[derive(Clone, Default)]
pub struct Secrets {
    values: Vec<String>,
}

const MASK: &str = "***";

impl Secrets {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a value, and the form it has inside a URL.
    pub fn add(&mut self, value: &str) {
        let encoded = encode(value);
        for value in [value.to_string(), encoded] {
            if !value.trim().is_empty() && !self.values.contains(&value) {
                self.values.push(value);
            }
        }
        // A long value first: it can contain a shorter one.
        self.values
            .sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn is_in(&self, text: &str) -> bool {
        self.values.iter().any(|value| text.contains(value))
    }

    /// The text with each secret value replaced by `***`.
    pub fn redact(&self, text: &str) -> String {
        self.values
            .iter()
            .fold(text.to_string(), |text, value| text.replace(value, MASK))
    }
}

impl fmt::Debug for Secrets {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Secrets({} values)", self.values.len())
    }
}

fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}
