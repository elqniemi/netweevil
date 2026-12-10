//! JSON bodies of responses that carry one long list (matrix cells, OD
//! pairs). The list is written by all cores into separate buffers and the
//! buffers are sent one after another, so a large response is neither
//! serialized on one thread nor copied into one allocation. The bytes equal
//! what `serde_json::to_vec` writes for the whole response.

use std::convert::Infallible;

use anyhow::{Context, Result};
use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use rayon::prelude::*;
use serde::Serialize;

/// Lists shorter than this are written on the calling thread.
const PARALLEL_ITEMS: usize = 2048;

/// A JSON body in consecutive pieces.
#[derive(Debug)]
pub(crate) struct JsonParts {
    parts: Vec<Bytes>,
}

impl JsonParts {
    /// The body of `envelope` with `items` as the value of its `key` list.
    /// `envelope` must serialize that list as empty (`"key":[]`), and `key`
    /// must be the first member of that name in the serialized envelope.
    pub(crate) fn splice<E, T>(envelope: &E, key: &str, items: &[T]) -> Result<Self>
    where
        E: Serialize,
        T: Serialize + Sync,
    {
        let mut head = serde_json::to_vec(envelope).context("serializing response")?;
        if items.is_empty() {
            return Ok(Self {
                parts: vec![head.into()],
            });
        }
        let marker = format!("\"{key}\":[]");
        let open = head
            .windows(marker.len())
            .position(|window| window == marker.as_bytes())
            .with_context(|| format!("response has no empty {key:?} list"))?
            + marker.len()
            - 1;
        let tail = head.split_off(open);
        let chunk = if items.len() < PARALLEL_ITEMS {
            items.len()
        } else {
            items
                .len()
                .div_ceil(rayon::current_num_threads().max(1) * 4)
                .max(PARALLEL_ITEMS / 2)
        };
        let lists = items
            .par_chunks(chunk)
            .enumerate()
            .map(|(index, chunk)| {
                // The first record of a chunk sizes the buffer; records of
                // one list are of similar length.
                let mut buffer = Vec::new();
                for (position, item) in chunk.iter().enumerate() {
                    if index > 0 || position > 0 {
                        buffer.push(b',');
                    }
                    serde_json::to_writer(&mut buffer, item)?;
                    if position == 0 {
                        buffer.reserve(buffer.len().saturating_mul(chunk.len() - 1));
                    }
                }
                Ok(Bytes::from(buffer))
            })
            .collect::<serde_json::Result<Vec<_>>>()
            .context("serializing response")?;
        let mut parts = Vec::with_capacity(lists.len() + 2);
        parts.push(head.into());
        parts.extend(lists);
        parts.push(tail.into());
        Ok(Self { parts })
    }

    fn len(&self) -> usize {
        self.parts.iter().map(Bytes::len).sum()
    }
}

impl IntoResponse for JsonParts {
    fn into_response(self) -> Response {
        let length = HeaderValue::from(self.len() as u64);
        let body = Body::from_stream(futures_util::stream::iter(
            self.parts.into_iter().map(Ok::<_, Infallible>),
        ));
        (
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                ),
                (header::CONTENT_LENGTH, length),
            ],
            body,
        )
            .into_response()
    }
}

/// Frees a long list on all cores: dropping a million records with owned
/// strings on one thread takes a visible share of a large request.
pub(crate) fn drop_in_parallel<T: Send>(items: Vec<T>) {
    if items.len() < PARALLEL_ITEMS {
        return;
    }
    items.into_par_iter().for_each(drop);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize)]
    struct Envelope {
        service: &'static str,
        result: Listing,
    }

    #[derive(Serialize)]
    struct Listing {
        count: usize,
        cells: Vec<Cell>,
        warnings: Vec<String>,
    }

    #[derive(Clone, Serialize)]
    struct Cell {
        id: String,
        value: Option<f64>,
    }

    fn spliced(count: usize) -> (Vec<u8>, Vec<u8>) {
        let cells = (0..count)
            .map(|index| Cell {
                id: format!("cell \"{index}\""),
                value: (index % 3 != 0).then_some(index as f64 / 7.0),
            })
            .collect::<Vec<_>>();
        let mut envelope = Envelope {
            service: "\"cells\":[] in a string",
            result: Listing {
                count,
                cells: Vec::new(),
                warnings: vec!["w".to_string()],
            },
        };
        let parts = JsonParts::splice(&envelope, "cells", &cells).expect("splice");
        let length = parts.len();
        let body = parts.parts.concat();
        assert_eq!(body.len(), length);
        envelope.result.cells = cells;
        (body, serde_json::to_vec(&envelope).expect("serialize"))
    }

    #[test]
    fn spliced_bodies_equal_plain_serialization() {
        for count in [0, 1, 2, 5, PARALLEL_ITEMS - 1, PARALLEL_ITEMS, 50_000] {
            let (body, expected) = spliced(count);
            assert!(body == expected, "{count} items differ");
        }
    }

    #[test]
    fn a_missing_list_is_an_error() {
        let envelope = Envelope {
            service: "s",
            result: Listing {
                count: 0,
                cells: Vec::new(),
                warnings: Vec::new(),
            },
        };
        assert!(JsonParts::splice(&envelope, "pairs", &[1]).is_err());
    }
}
