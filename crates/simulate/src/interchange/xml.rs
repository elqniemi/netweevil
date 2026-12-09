//! A small XML reader and writer helpers for the interchange formats.
//!
//! The reader covers what MATSim and SUMO files use: elements, attributes,
//! text, comments, processing instructions and a DOCTYPE line. It does not
//! check that the document is well formed.

use std::borrow::Cow;
use std::str::FromStr;

use anyhow::{Context, Result, bail};

#[derive(Debug)]
pub(crate) enum XmlEvent<'a> {
    /// An opening tag. `empty` marks `<name ... />`, which has no end tag.
    Start {
        name: &'a str,
        attrs: Attrs<'a>,
        empty: bool,
    },
    End {
        name: &'a str,
    },
    Text(Cow<'a, str>),
}

#[derive(Debug, Default)]
pub(crate) struct Attrs<'a>(Vec<(&'a str, Cow<'a, str>)>);

impl<'a> Attrs<'a> {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.as_ref())
    }

    pub fn require(&self, key: &str, element: &str) -> Result<&str> {
        self.get(key)
            .with_context(|| format!("<{element}> has no '{key}' attribute"))
    }

    pub fn parse<T: FromStr>(&self, key: &str, element: &str) -> Result<Option<T>> {
        match self.get(key) {
            None => Ok(None),
            Some(text) => text.trim().parse::<T>().map(Some).map_err(|_| {
                anyhow::anyhow!("<{element}> attribute {key}=\"{text}\" is not a valid value")
            }),
        }
    }

    pub fn require_parse<T: FromStr>(&self, key: &str, element: &str) -> Result<T> {
        self.parse(key, element)?
            .with_context(|| format!("<{element}> has no '{key}' attribute"))
    }
}

pub(crate) struct XmlReader<'a> {
    source: &'a str,
    position: usize,
}

impl<'a> XmlReader<'a> {
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            position: 0,
        }
    }

    fn skip_past(&mut self, marker: &str) -> Result<()> {
        match self.source[self.position..].find(marker) {
            Some(offset) => {
                self.position += offset + marker.len();
                Ok(())
            }
            None => bail!("XML ends inside a section that needs '{marker}'"),
        }
    }

    pub fn next_event(&mut self) -> Result<Option<XmlEvent<'a>>> {
        loop {
            let rest = &self.source[self.position..];
            if rest.is_empty() {
                return Ok(None);
            }
            if !rest.starts_with('<') {
                let end = rest.find('<').unwrap_or(rest.len());
                let text = rest[..end].trim();
                self.position += end;
                if text.is_empty() {
                    continue;
                }
                return Ok(Some(XmlEvent::Text(unescape(text))));
            }
            if rest.starts_with("<?") {
                self.skip_past("?>")?;
                continue;
            }
            if rest.starts_with("<!--") {
                self.skip_past("-->")?;
                continue;
            }
            if let Some(body) = rest.strip_prefix("<![CDATA[") {
                let end = body.find("]]>").context("XML ends inside CDATA")?;
                self.position += 9 + end + 3;
                return Ok(Some(XmlEvent::Text(Cow::Borrowed(&body[..end]))));
            }
            if rest.starts_with("<!") {
                // DOCTYPE, with or without an internal subset.
                let close = rest.find('>').context("XML ends inside a declaration")?;
                if rest[..close].contains('[') {
                    self.skip_past("]>")?;
                } else {
                    self.position += close + 1;
                }
                continue;
            }
            if let Some(body) = rest.strip_prefix("</") {
                let end = body.find('>').context("XML ends inside an end tag")?;
                self.position += 2 + end + 1;
                return Ok(Some(XmlEvent::End {
                    name: body[..end].trim(),
                }));
            }
            return self.start_tag().map(Some);
        }
    }

    fn start_tag(&mut self) -> Result<XmlEvent<'a>> {
        let source = self.source;
        let bytes = source.as_bytes();
        let mut cursor = self.position + 1;
        let name_start = cursor;
        while cursor < bytes.len()
            && !bytes[cursor].is_ascii_whitespace()
            && bytes[cursor] != b'>'
            && bytes[cursor] != b'/'
        {
            cursor += 1;
        }
        let name = &source[name_start..cursor];
        if name.is_empty() {
            bail!("XML tag without a name at byte {}", self.position);
        }
        let mut attrs = Vec::new();
        loop {
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor >= bytes.len() {
                bail!("XML ends inside <{name}>");
            }
            if bytes[cursor] == b'>' {
                self.position = cursor + 1;
                return Ok(XmlEvent::Start {
                    name,
                    attrs: Attrs(attrs),
                    empty: false,
                });
            }
            if bytes[cursor] == b'/' {
                if bytes.get(cursor + 1) != Some(&b'>') {
                    bail!("stray '/' in <{name}>");
                }
                self.position = cursor + 2;
                return Ok(XmlEvent::Start {
                    name,
                    attrs: Attrs(attrs),
                    empty: true,
                });
            }
            let key_start = cursor;
            while cursor < bytes.len() && bytes[cursor] != b'=' && bytes[cursor] != b'>' {
                cursor += 1;
            }
            if cursor >= bytes.len() || bytes[cursor] != b'=' {
                bail!("attribute without a value in <{name}>");
            }
            let key = source[key_start..cursor].trim();
            cursor += 1;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            let quote = *bytes
                .get(cursor)
                .with_context(|| format!("XML ends inside <{name}>"))?;
            if quote != b'"' && quote != b'\'' {
                bail!("attribute '{key}' of <{name}> has no quoted value");
            }
            cursor += 1;
            let value_start = cursor;
            while cursor < bytes.len() && bytes[cursor] != quote {
                cursor += 1;
            }
            if cursor >= bytes.len() {
                bail!("XML ends inside attribute '{key}' of <{name}>");
            }
            attrs.push((key, unescape(&source[value_start..cursor])));
            cursor += 1;
        }
    }
}

fn unescape(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some(end) = rest.find(';') else {
            break;
        };
        let entity = &rest[1..end];
        let replacement = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|dec| dec.parse().ok()))
                .and_then(char::from_u32),
        };
        match replacement {
            Some(character) => {
                out.push(character);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Text that is safe inside an attribute value.
pub(crate) fn escape(text: &str) -> Cow<'_, str> {
    if !text.contains(['&', '<', '>', '"', '\'']) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    Cow::Owned(out)
}

/// A number with at most `decimals` decimals and no trailing zeros.
pub(crate) fn number(value: f64, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    if !text.contains('.') {
        return text;
    }
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".to_string()
    } else {
        text.to_string()
    }
}

/// Seconds as `HH:MM:SS`.
pub(crate) fn clock(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        (total / 60) % 60,
        total % 60
    )
}

/// Seconds from `HH:MM:SS`, `HH:MM` or a number of seconds.
pub(crate) fn parse_time(text: &str) -> Option<f64> {
    let text = text.trim();
    if !text.contains(':') {
        return text.parse().ok().filter(|value: &f64| value.is_finite());
    }
    let mut seconds = 0.0;
    let mut parts = 0;
    for part in text.split(':') {
        seconds = seconds * 60.0 + part.parse::<f64>().ok()?;
        parts += 1;
    }
    match parts {
        2 => Some(seconds * 60.0),
        3 => Some(seconds),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_elements_attributes_and_text() {
        let source = r#"<?xml version="1.0"?>
<!DOCTYPE a SYSTEM "x.dtd">
<!-- note -->
<a name="x &amp; y"><b k='1'/><c> 1 2 3 </c></a>"#;
        let mut reader = XmlReader::new(source);
        let mut seen = Vec::new();
        while let Some(event) = reader.next_event().unwrap() {
            seen.push(match event {
                XmlEvent::Start { name, attrs, empty } => {
                    format!("+{name}:{}:{empty}", attrs.0.len())
                }
                XmlEvent::End { name } => format!("-{name}"),
                XmlEvent::Text(text) => format!("t{text}"),
            });
        }
        assert_eq!(
            seen,
            [
                "+a:1:false",
                "+b:1:true",
                "+c:0:false",
                "t1 2 3",
                "-c",
                "-a"
            ]
        );
        let mut reader = XmlReader::new(source);
        let Some(XmlEvent::Start { attrs, .. }) = reader.next_event().unwrap() else {
            panic!("start expected");
        };
        assert_eq!(attrs.get("name"), Some("x & y"));
        assert_eq!(escape("x & y"), "x &amp; y");
    }

    #[test]
    fn formats_and_parses_times() {
        assert_eq!(clock(3725.4), "01:02:05");
        assert_eq!(parse_time("01:02:05"), Some(3725.0));
        assert_eq!(parse_time("07:30"), Some(27000.0));
        assert_eq!(parse_time("12.5"), Some(12.5));
        assert_eq!(number(12.500, 3), "12.5");
        assert_eq!(number(3.0, 2), "3");
    }
}
