//! Frames of the binary route stream (`GET /v1/stream/routes`, protocol
//! `netweevil-routes/1`). All numbers are little-endian.
//!
//! Request frame, 40 bytes:
//!
//! | offset | type | field |
//! |---|---|---|
//! | 0 | u32 | `id`, chosen by the client and echoed in the answer |
//! | 4 | u32 | `op`: 1 route, 2 cancel the request with this `id` |
//! | 8 | f64 | origin longitude |
//! | 16 | f64 | origin latitude |
//! | 24 | f64 | destination longitude |
//! | 32 | f64 | destination latitude |
//!
//! Response frame, 40 bytes plus `extra_len` bytes:
//!
//! | offset | type | field |
//! |---|---|---|
//! | 0 | u32 | `id` of the request |
//! | 4 | u32 | `status`: 0 ok, 1 no route, 2 no snap, 3 error, 4 cancelled |
//! | 8 | f64 | travel time in seconds (NaN unless ok) |
//! | 16 | u64 | distance in metres (0 unless ok) |
//! | 24 | f64 | generalized cost (NaN unless ok) |
//! | 32 | u32 | `extra_len` |
//! | 36 | u32 | reserved, 0 |
//! | 40 | bytes | encoded polyline when geometry was requested; the UTF-8 message of an error |

/// Value of the HTTP `Upgrade` header.
pub const ROUTE_STREAM_PROTOCOL: &str = "netweevil-routes/1";

pub const REQUEST_FRAME_LEN: usize = 40;
pub const RESPONSE_HEADER_LEN: usize = 40;

pub const OP_ROUTE: u32 = 1;
pub const OP_CANCEL: u32 = 2;

pub const STATUS_OK: u32 = 0;
pub const STATUS_NO_ROUTE: u32 = 1;
pub const STATUS_NO_SNAP: u32 = 2;
pub const STATUS_ERROR: u32 = 3;
pub const STATUS_CANCELLED: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RouteRequestFrame {
    pub id: u32,
    pub op: u32,
    pub origin_lon: f64,
    pub origin_lat: f64,
    pub destination_lon: f64,
    pub destination_lat: f64,
}

fn f64_at(bytes: &[u8], offset: usize) -> f64 {
    f64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("8 bytes"))
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4 bytes"))
}

impl RouteRequestFrame {
    pub fn route(id: u32, pair: [f64; 4]) -> Self {
        Self {
            id,
            op: OP_ROUTE,
            origin_lon: pair[0],
            origin_lat: pair[1],
            destination_lon: pair[2],
            destination_lat: pair[3],
        }
    }

    pub fn cancel(id: u32) -> Self {
        Self {
            id,
            op: OP_CANCEL,
            origin_lon: 0.0,
            origin_lat: 0.0,
            destination_lon: 0.0,
            destination_lat: 0.0,
        }
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.id.to_le_bytes());
        out.extend_from_slice(&self.op.to_le_bytes());
        for value in [
            self.origin_lon,
            self.origin_lat,
            self.destination_lon,
            self.destination_lat,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }

    pub fn decode(bytes: &[u8; REQUEST_FRAME_LEN]) -> Self {
        Self {
            id: u32_at(bytes, 0),
            op: u32_at(bytes, 4),
            origin_lon: f64_at(bytes, 8),
            origin_lat: f64_at(bytes, 16),
            destination_lon: f64_at(bytes, 24),
            destination_lat: f64_at(bytes, 32),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RouteResponseFrame {
    pub id: u32,
    pub status: u32,
    pub travel_time_s: f64,
    pub distance_m: u64,
    pub generalized_cost: f64,
    /// Polyline bytes, or the message of an error.
    pub extra: Vec<u8>,
}

impl RouteResponseFrame {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(RESPONSE_HEADER_LEN + self.extra.len());
        out.extend_from_slice(&self.id.to_le_bytes());
        out.extend_from_slice(&self.status.to_le_bytes());
        out.extend_from_slice(&self.travel_time_s.to_le_bytes());
        out.extend_from_slice(&self.distance_m.to_le_bytes());
        out.extend_from_slice(&self.generalized_cost.to_le_bytes());
        out.extend_from_slice(&(self.extra.len() as u32).to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&self.extra);
        out
    }

    /// An encoded answer without a route.
    pub fn failure(id: u32, status: u32, message: &str) -> Vec<u8> {
        Self {
            id,
            status,
            travel_time_s: f64::NAN,
            distance_m: 0,
            generalized_cost: f64::NAN,
            extra: message.as_bytes().to_vec(),
        }
        .encode()
    }

    /// The fixed part of an answer and the length of the bytes after it.
    pub fn decode_header(bytes: &[u8; RESPONSE_HEADER_LEN]) -> (Self, usize) {
        (
            Self {
                id: u32_at(bytes, 0),
                status: u32_at(bytes, 4),
                travel_time_s: f64_at(bytes, 8),
                distance_m: u64::from_le_bytes(bytes[16..24].try_into().expect("8 bytes")),
                generalized_cost: f64_at(bytes, 24),
                extra: Vec::new(),
            },
            u32_at(bytes, 32) as usize,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let request = RouteRequestFrame::route(7, [6.5, 53.2, 6.6, 53.3]);
        let mut bytes = Vec::new();
        request.encode_into(&mut bytes);
        assert_eq!(bytes.len(), REQUEST_FRAME_LEN);
        assert_eq!(
            RouteRequestFrame::decode(bytes.as_slice().try_into().unwrap()),
            request
        );
        assert_eq!(RouteRequestFrame::cancel(9).op, OP_CANCEL);

        let response = RouteResponseFrame {
            id: 7,
            status: STATUS_OK,
            travel_time_s: 12.5,
            distance_m: 340,
            generalized_cost: 13.0,
            extra: b"abc".to_vec(),
        };
        let bytes = response.encode();
        assert_eq!(bytes.len(), RESPONSE_HEADER_LEN + 3);
        let (mut decoded, extra_len) =
            RouteResponseFrame::decode_header(bytes[..RESPONSE_HEADER_LEN].try_into().unwrap());
        assert_eq!(extra_len, 3);
        decoded.extra = bytes[RESPONSE_HEADER_LEN..].to_vec();
        assert_eq!(decoded, response);
    }
}
